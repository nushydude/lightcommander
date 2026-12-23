//! Tests of the helpers in the main window module.

use super::deferred::{ModalPromptGuard, apply_recycle_veto, build_delete_confirm_options};
use super::inline_edit::{compute_inline_rename_rect, measure_font_height};
use super::menus::{
    IDM_CMD_OPEN, IDM_CMD_OPEN_TAB, IDM_CMD_OPEN_WIN, IDM_CMD_RUN, IDM_CMD_RUN_AS_ADMIN,
    IDM_TREE_COPY_PATH, IDM_TREE_EVERYTHING, IDM_TREE_LIGHTFRAME, IDM_TREE_OPEN_TERMINAL,
    IDM_TREE_PROPS, IDM_TREE_SHOW_EXPLORER, append_run_actions, append_tree_folder_actions,
};
use super::refresh::{REFRESH_WAIT_MAX, same_listing, swap_listing};
use super::undo::{MAX_RECENT_OP_DETAIL_CHARS, MAX_RECENT_OP_REVEAL_KEYS};
use super::wndproc::wnd_proc_inner;
use super::*;
use crate::model::entry::{DirSnapshot, EntryRecord, compute_ext_offset};
use crate::model::filter::build_projection;
use crate::model::location::WidePath;
use crate::model::tab::HistoryEntry;

fn make_test_view(path: &str, count: usize, selected_count: usize) -> CommittedView {
    let wp = WidePath::from_str_lossless(path);
    let mut snap = DirSnapshot::new(Arc::new(wp.clone()));
    for i in 0..count {
        let name: Vec<u16> = format!("item_{i:04}.txt").encode_utf16().collect();
        let off = snap.name_arena.len() as u32;
        snap.name_arena.extend_from_slice(&name);
        snap.entries.push(EntryRecord {
            name_offset: off,
            name_len: name.len() as u16,
            ext_offset: compute_ext_offset(&name, false),
            attrs: 0x80,
            reparse_tag: 0,
            size: 100 + i as u64,
            modified_ft: 1,
        });
    }
    snap.is_complete = true;
    let snap = Arc::new(snap);
    let (ordered_indices, stats) = build_projection(&snap, "", true, SortSpec::default());
    let mut selected_keys = HashSet::new();
    for i in 0..selected_count.min(count) {
        selected_keys.insert(snap.entry_key(i));
    }
    CommittedView {
        location: Location::FsPath(wp),
        snapshot: snap,
        ordered_indices,
        base_sorted: None,
        stats,
        sort: SortSpec::default(),
        filter_text: String::new(),
        show_hidden: true,
        selected_keys,
        focused_key: None,
        top_anchor_key: None,
        keep_focused_visible: true,
        is_streaming: false,
        is_dirty: false,
    }
}

#[test]
fn title_shows_full_path_and_this_pc() {
    let ver = env!("CARGO_PKG_VERSION");
    assert_eq!(
        format_window_title(&Location::ThisPc),
        format!("This PC - LightCommander v{ver}")
    );
    assert_eq!(
        format_window_title(&Location::FsPath(WidePath::from_str_lossless(
            r"D:\Backup\AppData\npm-cache"
        ))),
        format!(r"D:\Backup\AppData\npm-cache - LightCommander v{ver}")
    );
}

#[test]
fn xbutton_maps_back_and_forward() {
    assert_eq!(command_for_xbutton(1), Some(Command::Back));
    assert_eq!(command_for_xbutton(2), Some(Command::Forward));
    assert_eq!(command_for_xbutton(0), None);
    assert_eq!(command_for_xbutton(5), None);
}

#[test]
fn take_loop_drops_refmut_before_body_borrows() {
    let cell = RefCell::new((Some(10usize), 0usize));
    loop {
        let item = cell.borrow_mut().0.take();
        let Some(v) = item else {
            break;
        };
        let current_sum = cell.borrow().1;
        cell.borrow_mut().1 = current_sum + v;
        if v == 10 {
            cell.borrow_mut().0 = Some(5);
        }
    }
    assert_eq!(cell.borrow().1, 15);
}

#[test]
fn in_place_refresh_preserves_forward_history_and_full_selection() {
    let mut tab = TabState::new(
        1,
        Location::FsPath(WidePath::from_str_lossless(r"C:\A")),
        SortSpec::default(),
        true,
    );
    tab.record_committed_history(HistoryEntry {
        location: Location::FsPath(WidePath::from_str_lossless(r"C:\A")),
        filter_text: String::new(),
        sort: SortSpec::default(),
        focused_key: None,
        top_anchor_key: None,
        keep_focused_visible: true,
        selection_sample: Vec::new(),
        selection_truncated: false,
    });
    tab.record_committed_history(HistoryEntry {
        location: Location::FsPath(WidePath::from_str_lossless(r"C:\B")),
        filter_text: String::new(),
        sort: SortSpec::default(),
        focused_key: None,
        top_anchor_key: None,
        keep_focused_visible: true,
        selection_sample: Vec::new(),
        selection_truncated: false,
    });
    // Navigate Back to A -> Forward B must remain available after F5 in-place refresh
    tab.history_cursor = Some(0);
    assert!(tab.can_go_forward());

    let view = make_test_view(r"C:\A", 300, 280);
    let refresh = InPlaceRefreshState {
        history_cursor: tab.history_cursor,
        filter_text: "item_".to_string(),
        sort: SortSpec {
            column: SortColumn::Size,
            direction: SortDirection::Descending,
        },
        selected_keys: view.selected_keys.clone(),
        focused_key: Some(view.snapshot.entry_key(5)),
        top_anchor_key: Some(view.snapshot.entry_key(2)),
        keep_focused_visible: true,
    };
    assert_eq!(refresh.selected_keys.len(), 280);
    assert!(should_skip_history_on_refresh(
        &refresh,
        tab.history.is_empty()
    ));
    assert_eq!(tab.history.len(), 2);
    assert!(tab.can_go_forward());
}

#[test]
fn selection_over_256_produces_truncation_notice() {
    let mut tab = TabState::new(
        1,
        Location::FsPath(WidePath::from_str_lossless(r"C:\Big")),
        SortSpec::default(),
        true,
    );
    tab.committed = Some(make_test_view(r"C:\Big", 300, 270));
    let he = tab.snapshot_for_history().expect("history entry");
    assert!(he.selection_truncated);
    assert_eq!(he.selection_sample.len(), MAX_HISTORY_SELECTION_KEYS);
    assert_eq!(
        history_truncation_notice(he.selection_truncated),
        Some("Selection exceeded 256 items and was partially restored.")
    );
    assert_eq!(history_truncation_notice(false), None);
}

#[test]
fn tab_drag_reorder_index_math_tracks_active_tab() {
    // No-ops when dropping adjacent to source
    assert_eq!(compute_tab_reorder(3, 0, 0, 0), None);
    assert_eq!(compute_tab_reorder(3, 0, 0, 1), None);
    assert_eq!(compute_tab_reorder(3, 1, 1, 1), None);
    assert_eq!(compute_tab_reorder(3, 1, 1, 2), None);

    // [A*, B, C] -> drag A(0) to end(3) => [B, C, A*], active=2
    assert_eq!(compute_tab_reorder(3, 0, 0, 3), Some((2, 2)));
    // [A, B*, C] -> drag A(0) between B & C (drop=2) => [B*, A, C], active=0
    assert_eq!(compute_tab_reorder(3, 1, 0, 2), Some((1, 0)));
    // [A, B*, C] -> drag C(2) before A (drop=0) => [C, A, B*], active=2
    assert_eq!(compute_tab_reorder(3, 1, 2, 0), Some((0, 2)));
    // [A, B*, C, D] -> drag D(3) between A & B (drop=1) => [A, D, B*, C], active=2
    assert_eq!(compute_tab_reorder(4, 1, 3, 1), Some((1, 2)));
}

#[test]
fn closed_tab_record_and_reopen_fallback() {
    let dir = std::env::temp_dir().join(format!(
        "lc-reopen-test-{}-{}",
        std::process::id(),
        crate::metrics::qpc_now()
    ));
    let missing = dir.join("missing_child");
    std::fs::create_dir_all(&dir).unwrap();

    let dir_wp = WidePath::from_os_str(dir.as_os_str());
    let missing_wp = WidePath::from_os_str(missing.as_os_str());

    let mut tab = TabState::new(
        7,
        Location::FsPath(missing_wp.clone()),
        SortSpec {
            column: SortColumn::DateModified,
            direction: SortDirection::Descending,
        },
        true,
    );
    tab.saved_filter = "report".to_string();
    let fk = EntryKey::from_slice(&"a.txt".encode_utf16().collect::<Vec<u16>>());
    tab.saved_focused_key = Some(fk.clone());

    let rec = build_closed_tab_record(&tab);
    assert_eq!(rec.location, Location::FsPath(missing_wp));
    assert_eq!(rec.sort.column, SortColumn::DateModified);
    assert_eq!(rec.filter_text, "report");
    assert!(rec.show_hidden);
    assert_eq!(rec.focused_key, Some(fk));

    let (resolved, notice) = resolve_reopen_location(&rec.location);
    assert_eq!(resolved, Location::FsPath(dir_wp));
    assert!(notice.is_some());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn per_folder_sort_lookup_falls_back_to_default() {
    let mut settings = Settings::default();
    let custom_dir = WidePath::from_str_lossless(r"C:\Projects\Custom");
    let other_dir = WidePath::from_str_lossless(r"C:\Projects\Other");
    let custom_sort = SortSpec {
        column: SortColumn::Size,
        direction: SortDirection::Descending,
    };
    set_folder_sort(&mut settings, &custom_dir, custom_sort);

    let custom_loc = Location::FsPath(custom_dir);
    let resolved_sort = resolve_folder_sort_for_target(&settings, &custom_loc);
    assert_eq!(resolved_sort, custom_sort);
    let new_tab = TabState::new(9, custom_loc, resolved_sort, settings.show_hidden);
    assert_eq!(new_tab.saved_sort, custom_sort);
    assert_eq!(
        resolve_folder_sort_for_target(&settings, &Location::FsPath(other_dir)),
        settings.default_sort
    );
    assert_eq!(
        resolve_folder_sort_for_target(&settings, &Location::ThisPc),
        settings.default_sort
    );
}

#[test]
fn reveal_refresh_selects_only_the_new_item_and_keeps_filter_sort_and_history() {
    let mut view = make_test_view(r"C:\Work", 5, 3);
    view.top_anchor_key = Some(view.snapshot.entry_key(4));
    view.keep_focused_visible = false;
    view.sort = SortSpec {
        column: SortColumn::DateModified,
        direction: SortDirection::Descending,
    };
    let sort = view.sort;
    let mut tab = TabState::new(1, view.location.clone(), SortSpec::default(), false);
    tab.committed = Some(view);
    tab.history_cursor = Some(2);
    tab.saved_filter = "item".to_string();

    let key = EntryKey::from_slice(&"item_new.txt".encode_utf16().collect::<Vec<u16>>());
    let refresh = reveal_refresh_state(&tab, key.clone());
    assert_eq!(refresh.selected_keys, HashSet::from([key.clone()]));
    assert_eq!(refresh.focused_key, Some(key));
    assert_eq!(refresh.top_anchor_key, None);
    assert!(refresh.keep_focused_visible);
    assert_eq!(refresh.sort, sort);
    assert_eq!(refresh.filter_text, "item");
    assert_eq!(refresh.history_cursor, Some(2));
    assert!(should_skip_history_on_refresh(&refresh, false));
}

/// Waits for the file worker and handles its results without window messages.
fn finish_file_worker(inner: &mut WindowInner) {
    let deadline = Instant::now() + 3 * REFRESH_WAIT_MAX;
    while inner.ops_is_busy() {
        assert!(Instant::now() < deadline, "the operation did not finish");
        std::thread::sleep(Duration::from_millis(1));
    }
    inner.handle_ops_done();
}

/// Drives `perform_undo` and `perform_redo` on a real, hidden window whose messages are never
/// pumped. Undoing an untouched new file is left out: it would use the user's Recycle Bin.
#[test]
fn undo_and_redo_drop_permanent_refusals_and_keep_temporary_ones() {
    use std::os::windows::fs::OpenOptionsExt;

    let root = std::env::temp_dir().join(format!(
        "lc-undo-window-{}-{}",
        std::process::id(),
        crate::metrics::qpc_now()
    ));
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let work_wp = WidePath::from_os_str(work.as_os_str());
    let app = AppWindow::create_and_show(LaunchOptions {
        initial_location: Some(Location::FsPath(work_wp.clone())),
        select_entry: None,
        limits: crate::model::entry::StorageLimits::default(),
        fake_mode: None,
        bench_actions: Vec::new(),
        bench_exit_after_settled_ms: None,
        metrics: None,
        settings_override: Some(root.join("settings.json")),
        theme_override: Some(ThemeKind::Light),
        size_override: Some((900, 600)),
        relaunch_tabs: RelaunchTabs::default(),
        shell_integrations: false,
    })
    .unwrap();
    {
        let mut inner = app.state.borrow_mut();
        let refusal = |inner: &mut WindowInner| {
            finish_file_worker(inner);
            match inner.deferred_ui.take() {
                Some(DeferredUiAction::MessageError { msg, .. }) => Some(msg),
                Some(_) => panic!("expected an error message"),
                None => None,
            }
        };
        // What the file code did to anything in this test, in order.
        let server_file = WidePath::from_str_lossless(r"\\server\share\a.txt");
        let actions = || -> Vec<(&str, WidePath)> {
            let log = crate::shell::file_ops::ACTION_LOG.lock().unwrap();
            log.iter()
                .filter(|(_, p)| p.is_same_or_descendant_of(&work_wp) || *p == server_file)
                .cloned()
                .collect()
        };
        let new_folder = |name: &str| {
            let path = create_new_folder(&work_wp, name).unwrap();
            let identity = capture_file_identity(&path);
            UndoOp::NewFolder { path, identity }
        };
        inner.undo_stack.push(new_folder("older"));
        let file = create_new_text_file(&work_wp).unwrap();
        let file_disk = PathBuf::from(file.to_os_string());
        inner.undo_stack.push(UndoOp::NewFile {
            stamp: capture_file_stamp(&file),
            path: file,
            contents: None,
        });
        inner.undo_stack.push(new_folder("filled"));
        std::fs::write(&file_disk, b"edited").unwrap();
        std::fs::write(work.join("filled").join("mine.txt"), b"mine").unwrap();
        let identities = || {
            [
                &file_disk,
                &work.join("filled"),
                &work.join("filled").join("mine.txt"),
            ]
            .map(|p| capture_file_identity(&WidePath::from_os_str(p.as_os_str())).unwrap())
        };
        let identities_before = identities();

        // Permanent refusals are shown once and leave the history. Nothing is deleted.
        inner.perform_undo();
        assert!(refusal(&mut inner).is_some_and(|m| m.contains("no longer empty")));
        assert_eq!(inner.undo_stack.undo_len(), 2);
        inner.perform_undo();
        assert!(refusal(&mut inner).is_some_and(|m| m.contains("was changed")));
        assert_eq!(inner.undo_stack.undo_len(), 1);
        assert_eq!(inner.undo_stack.redo_len(), 0);
        assert_eq!(actions(), [], "a refused step must not do anything");
        assert_eq!(std::fs::read(&file_disk).unwrap(), b"edited");
        assert_eq!(
            std::fs::read(work.join("filled").join("mine.txt")).unwrap(),
            b"mine"
        );
        assert_eq!(identities(), identities_before);

        // So are a folder that was replaced, and a file that has no Recycle Bin to go to.
        inner.undo_stack.push(new_folder("swapped"));
        std::fs::rename(work.join("swapped"), work.join("original")).unwrap();
        let swapped = create_new_folder(&work_wp, "swapped").unwrap();
        let swapped_id = capture_file_identity(&swapped);
        inner.perform_undo();
        assert!(refusal(&mut inner).is_some_and(|m| m.contains("was replaced")));
        assert_eq!(capture_file_identity(&swapped), swapped_id);
        inner.undo_stack.push(UndoOp::NewFile {
            path: server_file.clone(),
            stamp: None,
            contents: None,
        });
        inner.perform_undo();
        assert!(refusal(&mut inner).is_some_and(|m| m.contains("moved to the Recycle Bin")));
        assert_eq!(inner.undo_stack.undo_len(), 1);
        assert_eq!(actions(), [], "a refused step must not do anything");

        // A temporary refusal keeps the step, and it works once the folder is free.
        let in_use = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .custom_flags(0x0200_0000) // FILE_FLAG_BACKUP_SEMANTICS
            .open(work.join("older"))
            .unwrap();
        inner.perform_undo();
        assert!(refusal(&mut inner).is_some());
        assert_eq!(inner.undo_stack.undo_len(), 1);
        assert_eq!(actions(), [], "a refused step must not do anything");
        assert!(work.join("older").is_dir());
        drop(in_use);
        inner.perform_undo();
        assert_eq!(refusal(&mut inner), None);
        assert!(!work.join("older").exists());

        // Redo creates the folder again, and undo then accepts the new folder.
        inner.perform_redo();
        assert_eq!(refusal(&mut inner), None);
        assert!(work.join("older").is_dir());
        inner.perform_undo();
        assert_eq!(refusal(&mut inner), None);
        assert!(!work.join("older").exists());

        let older = WidePath::from_os_str(work.join("older").as_os_str());
        let done = [("remove folder", older.clone()), ("remove folder", older)];
        assert_eq!(actions(), done);

        // Redoing a delete where nothing can be recycled is refused and dropped.
        inner.undo_stack.push_redo(UndoOp::Recycle {
            pairs: vec![(
                WidePath::from_str_lossless(r"\\server\share\a.txt"),
                WidePath::from_slice(&[]),
            )],
            identities: Vec::new(),
        });
        inner.perform_redo();
        assert!(refusal(&mut inner).is_some_and(|m| m.contains("not repeated")));
        assert_eq!(
            inner.undo_stack.redo_len(),
            1,
            "only the older redo step is left"
        );
        assert_eq!(actions(), done, "a refused step must not do anything");
        assert_eq!(std::fs::read(&file_disk).unwrap(), b"edited");
        assert_eq!(identities(), identities_before);
    }
    let jobs = Rc::clone(&app.state.borrow().jobs);
    jobs.shutdown();
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(app.hwnd());
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// Controls notify the window from inside calls that are made while the state is borrowed.
#[test]
fn notifications_from_our_own_control_calls_do_not_panic() {
    let root = std::env::temp_dir().join(format!(
        "lc-reentry-window-{}-{}",
        std::process::id(),
        crate::metrics::qpc_now()
    ));
    std::fs::create_dir(&root).unwrap();
    let app = AppWindow::create_and_show(LaunchOptions {
        initial_location: Some(Location::FsPath(WidePath::from_os_str(root.as_os_str()))),
        select_entry: None,
        limits: crate::model::entry::StorageLimits::default(),
        fake_mode: None,
        bench_actions: Vec::new(),
        bench_exit_after_settled_ms: None,
        metrics: None,
        settings_override: Some(root.join("settings.json")),
        theme_override: Some(ThemeKind::Light),
        size_override: Some((900, 600)),
        relaunch_tabs: RelaunchTabs::default(),
        shell_integrations: false,
    })
    .unwrap();
    let hwnd = app.hwnd();
    // Called directly, because main_wnd_proc would hide a panic.
    let typed = || unsafe {
        let wparam = WPARAM(IDC_EDIT_FILTER | (EN_CHANGE as usize) << 16);
        wnd_proc_inner(hwnd, WM_COMMAND, wparam, LPARAM(0));
        KillTimer(Some(hwnd), IDT_FILTER_DEBOUNCE).is_ok()
    };
    assert!(typed(), "typing starts the filter timer");

    let mut nmtv = NMTREEVIEWW {
        action: windows::Win32::UI::Controls::TVE_EXPAND,
        ..Default::default()
    };
    nmtv.hdr.idFrom = IDC_TREEVIEW;
    {
        let mut inner = app.state.borrow_mut();
        inner.deferred_ui = Some(DeferredUiAction::ShowChooseDetails);
        assert!(
            !typed(),
            "our own text change must not start the filter timer"
        );
        for code in [TVN_ITEMEXPANDINGW, TVN_ITEMEXPANDEDW, TVN_SELCHANGEDW] {
            nmtv.hdr.code = code;
            let lparam = LPARAM(&nmtv as *const _ as isize);
            unsafe { wnd_proc_inner(hwnd, WM_NOTIFY, WPARAM(IDC_TREEVIEW), lparam) };
        }
        assert!(
            inner.deferred_ui.take().is_some(),
            "a queued action must wait for the code that queued it"
        );

        // F6 moves the focus only after the state is released.
        inner.cycle_focus_region(true);
        assert!(inner.pending_sync.focus_target.take().is_some());

        // A failed sort or filter ends the wait, but only for the request it belongs to.
        let (tab_id, nav_gen, rev) = {
            let tab = inner.active_tab();
            (tab.tab_id, tab.nav_gen, tab.view_rev)
        };
        inner.proj_pending = true;
        inner.handle_projection_failed(tab_id, nav_gen, rev + 1);
        assert!(inner.proj_pending);
        inner.handle_projection_failed(tab_id, nav_gen, rev);
        assert!(!inner.proj_pending);
        assert!(inner.status_banner_notice.is_some());
    }
    let jobs = Rc::clone(&app.state.borrow().jobs);
    jobs.shutdown();
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn keyboard_moves_on_the_toolbar_are_spoken_once_and_without_a_borrow() {
    let t = RefreshTestApp::new("toolbar-speech", 1);
    let spoken = Rc::new(RefCell::new(Vec::new()));
    let state = Rc::clone(&t.app.state);
    let log = Rc::clone(&spoken);
    let _listening = crate::ui::accessibility::testing::listen(move |hwnd, text| {
        // A screen reader may call the window procedure from here.
        let inner = state.try_borrow_mut().expect("the state is still borrowed");
        assert_eq!(hwnd, inner.hwnd);
        log.borrow_mut().push(text);
    });

    // F6 until the toolbar has the focus.
    for _ in 0..5 {
        t.app.state.borrow_mut().cycle_focus_region(true);
        flush_win_sync(&t.app.state);
        if t.app.state.borrow().focused_chrome_idx.is_some() {
            break;
        }
    }
    let name = |idx: usize| {
        format_chrome_button_accessible_name(&t.app.state.borrow().chrome.buttons[idx])
    };
    assert_eq!(spoken.take(), [name(0)]);

    assert!(t.app.handle_chrome_focus_key(VK_END.0));
    let last = t.app.state.borrow().focused_chrome_idx.unwrap();
    assert_eq!(spoken.take(), [name(last)]);
    assert_eq!(name(last), "More options (Alt+M)");
    assert!(t.app.handle_chrome_focus_key(VK_END.0));
    assert!(spoken.take().is_empty(), "the focus did not move");
    assert!(t.app.handle_chrome_focus_key(VK_LEFT.0));
    assert_eq!(spoken.take(), ["View options, menu"]);

    // The mouse does not speak.
    let rect = t.app.state.borrow().chrome.buttons[last].rect;
    let at = LPARAM((rect.left + 4) as isize | ((rect.top + 4) as isize) << 16);
    unsafe { wnd_proc_inner(t.app.hwnd(), WM_MOUSEMOVE, WPARAM(0), at) };
    assert!(spoken.take().is_empty());
}

/// A real window on a folder of its own, whose messages are handled by `pump_until`.
struct RefreshTestApp {
    app: AppWindow,
    root: PathBuf,
    work: PathBuf,
}

impl RefreshTestApp {
    fn new(tag: &str, files: usize) -> Self {
        let root = std::env::temp_dir().join(format!(
            "lc-{tag}-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        for i in 0..files {
            std::fs::write(work.join(format!("item_{i:04}.txt")), b"x").unwrap();
        }
        let app = AppWindow::create_and_show(LaunchOptions {
            initial_location: Some(Location::FsPath(WidePath::from_os_str(work.as_os_str()))),
            select_entry: None,
            limits: crate::model::entry::StorageLimits::default(),
            fake_mode: None,
            bench_actions: Vec::new(),
            bench_exit_after_settled_ms: None,
            metrics: None,
            settings_override: Some(root.join("settings.json")),
            theme_override: Some(ThemeKind::Light),
            size_override: Some((900, 600)),
            relaunch_tabs: RelaunchTabs::default(),
            shell_integrations: false,
        })
        .unwrap();
        let me = Self { app, root, work };
        me.pump_until("the first load", |inner| {
            let view = inner.active_tab().committed.as_ref();
            view.is_some_and(|v| !v.is_streaming && v.ordered_indices.len() == files)
                && !inner.proj_pending
                && inner.pending_sync.lv_sync.is_none()
        });
        me
    }

    /// Handles window messages until `done`, and checks `done` after each of them. One message
    /// can deliver several results of the workers, so a state between two of them may never be
    /// seen here. To act in such a state, use `handle_results_until`.
    fn pump_until(&self, what: &str, mut done: impl FnMut(&mut WindowInner) -> bool) {
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
        };
        // Only ends a hang. On a busy machine a refresh alone may wait REFRESH_WAIT_MAX.
        let deadline = Instant::now() + 3 * REFRESH_WAIT_MAX;
        loop {
            if done(&mut self.app.state.borrow_mut()) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            let mut msg = MSG::default();
            if unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&msg) };
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    /// Handles the results of the workers one at a time until `done`, and no window messages.
    fn handle_results_until(
        &self,
        what: &str,
        inner: &mut WindowInner,
        done: impl Fn(&WindowInner) -> bool,
    ) {
        let deadline = Instant::now() + 3 * REFRESH_WAIT_MAX;
        while !done(inner) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            match inner.jobs.try_recv() {
                Some(event) => inner.handle_job_event(event),
                None => std::thread::sleep(Duration::from_millis(1)),
            }
        }
    }

    fn work_path(&self) -> WidePath {
        WidePath::from_os_str(self.work.as_os_str())
    }

    /// Selects rows by name, as a click would leave them in both the model and the control.
    fn select(&self, names: &[&str]) {
        {
            let mut inner = self.app.state.borrow_mut();
            let idx = inner.active_tab;
            let view = inner.tabs[idx].committed.as_mut().unwrap();
            view.selected_keys = names.iter().copied().map(key).collect();
            view.focused_key = names.first().copied().map(key);
            view.top_anchor_key = None;
            inner.sync_active_view_to_listview(true, false);
        }
        flush_win_sync(&self.app.state);
    }
}

impl Drop for RefreshTestApp {
    fn drop(&mut self) {
        let jobs = Rc::clone(&self.app.state.borrow().jobs);
        jobs.shutdown();
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.app.hwnd());
        }
        // Settings that are still being written would bring the folder back.
        let saver = self.app.state.borrow().settings_saver.clone();
        if let Some(saver) = saver {
            let _ = saver.flush(Duration::from_secs(5));
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Keeps every path lookup on the drive of the test folder waiting until the result is dropped.
fn hold_disk(t: &RefreshTestApp) -> Vec<std::sync::mpsc::Sender<()>> {
    let probes = t.app.state.borrow().jobs.path_probes();
    crate::jobs::hold_lookups(&probes, &t.work_path())
}

fn work_link(t: &RefreshTestApp, target: &std::path::Path) -> String {
    let target = WidePath::from_os_str(target.as_os_str());
    let link = create_shortcut_lnk(&target, &t.work_path()).unwrap();
    String::from_utf16_lossy(link.file_name_u16())
}

/// Two shortcuts, to a folder and to a file, in the folder that is shown.
fn app_with_links(tag: &str) -> (RefreshTestApp, String, String) {
    let t = RefreshTestApp::new(tag, 2);
    std::fs::create_dir(t.root.join("target")).unwrap();
    let to_folder = work_link(&t, &t.root.join("target"));
    let to_file = work_link(&t, &t.work.join("item_0000.txt"));
    t.app.state.borrow_mut().start_in_place_refresh(0, true);
    t.pump_until("the shortcuts", |inner| {
        let view = inner.active_tab().committed.as_ref().unwrap();
        view.ordered_indices.len() == 4 && inner.refresh.is_none() && !inner.proj_pending
    });
    (t, to_folder, to_file)
}

/// Shows an archive with three text files, each of which contains its own name.
fn app_with_archive(tag: &str) -> RefreshTestApp {
    use std::io::Write;
    let t = RefreshTestApp::new(tag, 1);
    let path = t.root.join("a.zip");
    let mut zw = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    for name in ["a.txt", "b.txt", "c.txt"] {
        zw.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zw.write_all(name.as_bytes()).unwrap();
    }
    zw.finish().unwrap();
    t.app.state.borrow_mut().start_navigation(
        0,
        Location::Archive {
            archive: WidePath::from_os_str(path.as_os_str()),
            inner: String::new(),
        },
        None,
        None,
    );
    flush_win_sync(&t.app.state);
    t.pump_until("the archive", |inner| {
        let view = inner.active_tab().committed.as_ref();
        view.is_some_and(|v| !v.is_streaming && v.ordered_indices.len() == 3)
            && !inner.proj_pending
            && inner.pending_sync.lv_sync.is_none()
    });
    t.select(&["a.txt"]);
    t
}

fn pump_until_shown(t: &RefreshTestApp, text: &str) {
    t.pump_until(text, |inner| {
        let shown = inner.quicklook.as_ref().and_then(|ql| ql.shown_text());
        shown.is_some_and(|shown| shown.contains(text))
    });
}

/// Takes the next answer of the archive preview worker without handling it.
fn take_preview(inner: &mut WindowInner) -> JobEvent {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match inner.jobs.try_recv() {
            Some(ev @ JobEvent::ArchiveTempExtracted { .. }) => return ev,
            Some(ev) => inner.handle_job_event(ev),
            None => std::thread::sleep(Duration::from_millis(1)),
        }
        assert!(Instant::now() < deadline, "no preview arrived");
    }
}

fn queued_preview(inner: &WindowInner) -> Option<String> {
    match &inner.deferred_ui {
        Some(DeferredUiAction::OpenQuickLook { target, .. }) => Some(target.display_name()),
        _ => None,
    }
}

#[test]
fn stepping_through_an_archive_previews_the_focused_item() {
    let t = app_with_archive("ql-step");
    t.app.state.borrow_mut().toggle_quicklook();
    pump_until_shown(&t, "a.txt");
    send(&t, WM_APP_QUICKLOOK_STEP, 1);
    pump_until_shown(&t, "b.txt");

    // Two steps before any result is handled: only the last one is shown.
    send(&t, WM_APP_QUICKLOOK_STEP, 1);
    send(&t, WM_APP_QUICKLOOK_STEP, 0);
    assert!(
        !t.app
            .state
            .borrow()
            .quicklook
            .as_ref()
            .unwrap()
            .shown_text()
            .is_some()
    );
    pump_until_shown(&t, "b.txt");

    let mut inner = t.app.state.borrow_mut();
    inner.step_quicklook(1);
    let late = take_preview(&mut inner);
    inner.step_quicklook(-1);
    inner.handle_job_event(late);
    assert_eq!(inner.quicklook.as_ref().unwrap().shown_text(), None);

    // An error is shown in the open preview, not in a dialog for every step.
    let mut error = take_preview(&mut inner);
    if let JobEvent::ArchiveTempExtracted { result, .. } = &mut error {
        *result = Err(ArchiveError::Other("too large".to_string()));
    }
    inner.handle_job_event(error);
    assert!(inner.deferred_ui.is_none());
    let shown = inner.quicklook.as_ref().unwrap().shown_text();
    assert!(shown.is_some_and(|s| s.contains("too large")));
    inner.close_quicklook();
    drop(inner);
    flush_win_sync(&t.app.state);
}

#[test]
fn a_late_archive_preview_neither_opens_nor_asks_for_anything() {
    type Leave = fn(&mut WindowInner, Location);
    let ways: [(&str, Leave); 4] = [
        ("closed", |inner, _| inner.toggle_quicklook()),
        ("other tab", |inner, folder| {
            inner.open_tab(folder, true);
        }),
        ("tab closed", |inner, folder| {
            inner.open_tab(folder, false);
            inner.close_tab(0);
        }),
        ("left the archive", |inner, folder| {
            inner.start_navigation(0, folder, None, None);
        }),
    ];
    for (way, leave) in ways {
        for answered_first in [false, true] {
            let t = app_with_archive("ql-late");
            // Not This PC: a read of it that is cut short here can hang in a drive's driver.
            let folder = Location::FsPath(t.work_path());
            let mut inner = t.app.state.borrow_mut();
            inner.toggle_quicklook();
            let answer = take_preview(&mut inner);
            if answered_first {
                inner.handle_job_event(answer);
                assert_eq!(queued_preview(&inner).as_deref(), Some("a.txt"));
                leave(&mut inner, folder);
            } else {
                leave(&mut inner, folder);
                inner.handle_job_event(answer);
            }
            assert_eq!(queued_preview(&inner), None, "{way}, {answered_first}");
            assert!(inner.quicklook.is_none(), "{way}");
            assert!(!inner.jobs.archive_preview_pending(), "{way}");
        }
    }

    // A question for a password that nobody needs any more is not asked. If it were, this
    // test would wait in the dialog.
    let t = app_with_archive("ql-late-pw");
    {
        let mut inner = t.app.state.borrow_mut();
        inner.toggle_quicklook();
        let mut answer = take_preview(&mut inner);
        if let JobEvent::ArchiveTempExtracted { result, .. } = &mut answer {
            *result = Err(ArchiveError::PasswordRequired);
        }
        inner.handle_job_event(answer);
        assert!(matches!(
            inner.deferred_ui,
            Some(DeferredUiAction::ArchivePasswordPrompt { .. })
        ));
        inner.close_quicklook();
    }
    drain_deferred_ui(&t.app.state);
}

#[test]
fn a_preview_that_is_on_its_way_follows_the_selection() {
    let t = app_with_archive("ql-follow");
    for handled_first in [false, true] {
        t.select(&["a.txt"]);
        let mut inner = t.app.state.borrow_mut();
        inner.toggle_quicklook();
        let mut answer = Some(take_preview(&mut inner));
        if handled_first && let Some(answer) = answer.take() {
            inner.handle_job_event(answer);
            assert_eq!(queued_preview(&inner).as_deref(), Some("a.txt"));
        }
        let view = inner.tabs[0].committed.as_mut().unwrap();
        view.focused_key = Some(key("c.txt"));
        inner.update_quicklook_for_focused();
        if let Some(late) = answer {
            inner.handle_job_event(late);
        }
        assert_eq!(queued_preview(&inner), None);
        let next = take_preview(&mut inner);
        inner.handle_job_event(next);
        assert_eq!(queued_preview(&inner).as_deref(), Some("c.txt"));
        inner.close_quicklook();
        assert_eq!(queued_preview(&inner), None);
    }
}

#[test]
fn a_new_active_tab_closes_quick_look() {
    type Open = fn(&mut WindowInner, WidePath);
    let ways: [(&str, Open); 3] = [
        ("reopened", |inner, _| inner.reopen_closed_tab()),
        ("duplicated", |inner, _| inner.duplicate_active_tab()),
        ("revealed", |inner, folder| {
            inner.reveal_transfer_targets(folder, vec![key("item_0000.txt")])
        }),
    ];
    for (way, open) in ways {
        let t = app_with_archive("ql-new-tab");
        let folder = t.work_path();
        {
            let mut inner = t.app.state.borrow_mut();
            inner.open_tab(Location::FsPath(folder.clone()), false);
            inner.close_tab(1);
            inner.toggle_quicklook();
        }
        pump_until_shown(&t, "a.txt");
        let mut inner = t.app.state.borrow_mut();
        // Now it says "Loading" for the next item.
        inner.step_quicklook(1);
        open(&mut inner, folder);
        assert_eq!((inner.tabs.len(), inner.active_tab), (2, 1), "{way}");
        assert!(inner.quicklook.is_none(), "{way}");
        assert!(!inner.jobs.archive_preview_pending(), "{way}");
        drop(inner);
        flush_win_sync(&t.app.state);
    }
}

#[test]
fn a_password_entered_in_the_meantime_is_used_without_asking_again() {
    let t = app_with_archive("ql-known-pw");
    {
        let mut inner = t.app.state.borrow_mut();
        inner.toggle_quicklook();
        let mut answer = take_preview(&mut inner);
        let JobEvent::ArchiveTempExtracted {
            archive, result, ..
        } = &mut answer
        else {
            unreachable!()
        };
        let archive = archive.clone();
        *result = Err(ArchiveError::PasswordRequired);
        inner.handle_job_event(answer);
        let name = archive.to_string_lossy().to_lowercase();
        inner.archive_passwords.insert(name.clone(), String::new());
        assert_eq!(inner.password_entered_since(&archive, false), None);
        inner.archive_passwords.insert(name, "known".to_string());
        assert_eq!(inner.password_entered_since(&archive, true), None);
    }
    // If it asked, this test would wait in the dialog.
    drain_deferred_ui(&t.app.state);
    let mut inner = t.app.state.borrow_mut();
    assert!(inner.jobs.archive_preview_pending());
    let answer = take_preview(&mut inner);
    inner.handle_job_event(answer);
    assert_eq!(queued_preview(&inner).as_deref(), Some("a.txt"));
    inner.close_quicklook();
}

#[test]
fn commands_do_not_act_on_a_focused_item_that_the_filter_hides() {
    let t = RefreshTestApp::new("hidden-focus", 3);
    t.select(&["item_0000.txt"]);
    t.app
        .state
        .borrow_mut()
        .apply_filter_text("0002".to_string());
    t.pump_until("the filter", |inner| {
        let view = inner.active_tab().committed.as_ref().unwrap();
        view.ordered_indices.len() == 1 && !inner.proj_pending
    });
    let mut inner = t.app.state.borrow_mut();
    let view = inner.tabs[0].committed.as_mut().unwrap();
    view.focused_key = Some(key("item_0000.txt"));
    assert!(inner.focused_row_target().is_none());
    inner.execute_command(Command::OpenFocused);
    assert!(inner.deferred_ui.is_none());
    let view = inner.tabs[0].committed.as_mut().unwrap();
    view.focused_key = Some(key("item_0002.txt"));
    let shown = inner.focused_row_target().map(|(_, p)| p.display_name());
    assert_eq!(shown.as_deref(), Some("item_0002.txt"));
}

fn no_lookup(inner: &WindowInner) -> bool {
    inner.pending_probes.is_empty()
}

#[test]
fn shortcuts_open_as_before_once_their_target_is_known() {
    let (t, to_folder, to_file) = app_with_links("link-open");
    // The shortcut stores the long path, while the temp folder may be given as a short one.
    let target = t.root.join("target").canonicalize().unwrap();
    let is_target = |tab: &TabState| {
        tab.visible_location().as_fs_path().is_some_and(|p| {
            let shown = std::path::PathBuf::from(p.to_os_string());
            shown.canonicalize().is_ok_and(|shown| shown == target)
        })
    };

    t.select(&[&to_file]);
    {
        let mut inner = t.app.state.borrow_mut();
        inner.execute_command(Command::OpenFocused);
        t.handle_results_until("the file", &mut inner, no_lookup);
        // Taken before it can start anything.
        assert!(matches!(
            inner.deferred_ui.take(),
            Some(DeferredUiAction::OpenFileViaShell(p)) if p.to_string_lossy().ends_with(&to_file)
        ));

        // The menu offers this for every shortcut, but nothing else is started by it.
        inner.execute_command(Command::OpenFocusedFolderInNewTab);
        t.handle_results_until("no folder", &mut inner, no_lookup);
        assert!(inner.deferred_ui.is_none());
        assert_eq!(inner.tabs.len(), 1);
        assert!(inner.status_banner_notice.take().is_some());
    }

    t.select(&[&to_folder]);
    let mut inner = t.app.state.borrow_mut();
    inner.execute_command(Command::OpenFocusedFolderInNewTab);
    t.handle_results_until("the new tab", &mut inner, no_lookup);
    assert_eq!((inner.tabs.len(), inner.active_tab), (2, 0));
    assert!(is_target(&inner.tabs[1]));
    inner.execute_command(Command::OpenFocused);
    t.handle_results_until("the folder", &mut inner, no_lookup);
    assert!(is_target(&inner.tabs[0]));
    assert!(inner.deferred_ui.is_none());
}

#[test]
fn a_menu_for_a_shortcut_opens_while_its_target_hangs() {
    let (t, _, to_file) = app_with_links("link-menu");
    t.select(&[&to_file]);
    let _held = hold_disk(&t);
    let mut inner = t.app.state.borrow_mut();
    inner.prepare_list_context_menu(POINT::default());
    let Some(DeferredUiAction::PopupMenu { items, .. }) = inner.deferred_ui.take() else {
        panic!("no menu");
    };
    for id in [IDM_CMD_OPEN, IDM_CMD_OPEN_TAB, IDM_CMD_OPEN_WIN] {
        let offered = |e: &PopupMenuEntry| matches!(e, PopupMenuEntry::Item(i) if i.id == id);
        assert!(items.iter().any(offered), "{id}");
    }
    assert!(no_lookup(&inner));
}

#[test]
fn a_late_answer_about_a_shortcut_does_nothing_after_the_user_moved_on() {
    let (t, to_folder, to_file) = app_with_links("link-late");
    open_other_tab(&t, 1);
    type MoveOn = fn(&mut WindowInner);
    let ways: [(&str, MoveOn); 4] = [
        ("Esc", |inner| inner.execute_command(Command::CancelPending)),
        ("another tab", |inner| inner.switch_to_tab(1)),
        ("a dialog", |inner| inner.in_modal_prompt = true),
        ("another item", |inner| {
            let idx = inner.active_tab;
            let view = inner.tabs[idx].committed.as_mut().unwrap();
            view.focused_key = Some(key("item_0001.txt"));
        }),
    ];
    for link in [&to_folder, &to_file] {
        for (way, move_on) in ways {
            t.app.state.borrow_mut().switch_to_tab(0);
            flush_win_sync(&t.app.state);
            t.pump_until("the first tab", |inner| {
                inner.active_tab().pending.is_none() && inner.refresh.is_none()
            });
            t.select(&[link]);
            let held = hold_disk(&t);
            let mut inner = t.app.state.borrow_mut();
            let shown = inner.tabs[0].visible_location().clone();
            inner.execute_command(Command::OpenFocused);
            assert!(inner.is_opening_shortcut(), "{way}");
            move_on(&mut inner);
            assert!(!inner.is_opening_shortcut() || way == "a dialog" || way == "another item");
            drop(held);
            t.handle_results_until("the answer", &mut inner, no_lookup);
            assert!(inner.deferred_ui.is_none(), "{way}");
            assert_eq!(*inner.tabs[0].visible_location(), shown, "{way}");
            assert_eq!(inner.tabs.len(), 2);
            inner.in_modal_prompt = false;
        }
    }
}

#[test]
fn reopening_a_tab_does_not_wait_for_the_disk() {
    let t = RefreshTestApp::new("reopen", 2);
    let gone = t.root.join("gone");
    std::fs::create_dir(&gone).unwrap();
    let gone_wp = WidePath::from_os_str(gone.as_os_str());
    let close_gone_tab = || {
        let mut inner = t.app.state.borrow_mut();
        inner.closed_tabs.push_back(ClosedTabRecord {
            location: Location::FsPath(gone_wp.clone()),
            sort: SortSpec::default(),
            filter_text: "x".into(),
            show_hidden: false,
            focused_key: None,
        });
    };
    let is_at = |tab: &TabState, path: &std::path::Path| {
        tab.visible_location().as_fs_path() == Some(&WidePath::from_os_str(path.as_os_str()))
    };

    close_gone_tab();
    t.app.state.borrow_mut().reopen_closed_tab();
    t.pump_until("the folder", |inner| inner.active_tab().committed.is_some());
    {
        let mut inner = t.app.state.borrow_mut();
        assert!(is_at(inner.active_tab(), &gone));
        assert_eq!(inner.active_tab().saved_filter, "x");
        inner.close_tab(1);
        inner.closed_tabs.clear();
    }
    std::fs::remove_dir(&gone).unwrap();

    // A missing folder still leads to the nearest one that is left, without its filter.
    close_gone_tab();
    t.app.state.borrow_mut().reopen_closed_tab();
    t.pump_until("the parent", |inner| {
        inner.active_tab().committed.is_some() && is_at(inner.active_tab(), &t.root)
    });
    {
        let mut inner = t.app.state.borrow_mut();
        let notice = inner.status_banner_notice.take();
        assert!(notice.is_some_and(|n| n.contains("Original folder missing")));
        assert_eq!(inner.active_tab().saved_filter, "");
        inner.close_tab(1);
        inner.closed_tabs.clear();
    }

    // An answer that comes after the user went elsewhere in that tab changes nothing.
    let held = hold_disk(&t);
    close_gone_tab();
    t.app.state.borrow_mut().reopen_closed_tab();
    t.pump_until("the error", |inner| inner.active_tab().error.is_some());
    let mut inner = t.app.state.borrow_mut();
    assert_eq!(inner.pending_probes.len(), 1);
    let active = inner.active_tab;
    inner.start_navigation(active, Location::FsPath(t.work_path()), None, None);
    drop(held);
    t.handle_results_until("the other folder", &mut inner, |inner| {
        inner.active_tab().committed.is_some()
    });
    assert!(is_at(inner.active_tab(), &t.work));
    assert!(inner.status_banner_notice.is_none());
}

fn send(t: &RefreshTestApp, msg: u32, wparam: usize) -> isize {
    unsafe { SendMessageW(t.app.hwnd(), msg, Some(WPARAM(wparam)), Some(LPARAM(0))) }.0
}

fn saved_settings(t: &RefreshTestApp) -> Settings {
    load_settings(Some(t.root.join("settings.json"))).settings
}

fn open_top_and_reopen_tabs(t: &RefreshTestApp, reopen: bool) -> Vec<String> {
    let mut inner = t.app.state.borrow_mut();
    inner.settings.reopen_previous_tabs = reopen;
    inner.open_tab(
        Location::FsPath(WidePath::from_os_str(t.root.as_os_str())),
        false,
    );
    [&t.work, &t.root]
        .map(|p| p.to_string_lossy().into_owned())
        .to_vec()
}

#[test]
fn session_end_saves_tabs_and_placement() {
    let t = RefreshTestApp::new("session-end", 2);
    let tabs = open_top_and_reopen_tabs(&t, true);

    assert_eq!(send(&t, WM_QUERYENDSESSION, 0), 1);
    send(&t, WM_ENDSESSION, 0);
    assert!(!t.root.join("settings.json").exists());
    t.pump_until("the other tab", |inner| inner.tabs[1].committed.is_some());

    send(&t, WM_ENDSESSION, 1);
    let saved = saved_settings(&t);
    assert_eq!(saved.last_session_tabs, tabs);
    assert_ne!(saved.placement.x, i32::MIN);
}

fn shutdown_block_reason(t: &RefreshTestApp) -> Option<String> {
    use windows::Win32::System::Shutdown::ShutdownBlockReasonQuery;
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    unsafe { ShutdownBlockReasonQuery(t.app.hwnd(), Some(PWSTR(buf.as_mut_ptr())), &mut len) }
        .ok()
        .map(|()| String::from_utf16_lossy(&buf[..buf.iter().position(|c| *c == 0).unwrap()]))
}

#[test]
fn running_file_operation_blocks_the_session_end() {
    let t = RefreshTestApp::new("session-busy", 1);
    let dest = t.root.join("dest");
    std::fs::create_dir(&dest).unwrap();
    std::fs::write(dest.join("item_0000.txt"), b"old").unwrap();
    // Waits for an answer about the name, which this test never gives.
    let ops = t.app.state.borrow_mut().ensure_ops_sta();
    ops.submit(
        WriteVerb::Copy,
        vec![WidePath::from_os_str(
            t.work.join("item_0000.txt").as_os_str(),
        )],
        Some(WidePath::from_os_str(dest.as_os_str())),
        false,
        t.app.hwnd(),
    )
    .unwrap();

    for _ in 0..2 {
        assert_eq!(send(&t, WM_QUERYENDSESSION, 0), 0);
        assert!(shutdown_block_reason(&t).is_some_and(|r| r.contains("file operation")));
        // The user kept Windows running.
        send(&t, WM_ENDSESSION, 0);
        assert_eq!(shutdown_block_reason(&t), None);
        assert!(ops.is_busy());
    }

    assert_eq!(send(&t, WM_QUERYENDSESSION, 0), 0);
    ops.request_cancel();
    let deadline = Instant::now() + Duration::from_secs(20);
    while ops.is_busy() {
        assert!(Instant::now() < deadline, "the copy did not stop");
        std::thread::sleep(Duration::from_millis(1));
    }
    // Its summary would open a dialog.
    assert!(ops.pop_result().is_some());
    send(&t, WM_APP_OPS_DONE, 0);
    assert_eq!(shutdown_block_reason(&t), None);
    assert_eq!(send(&t, WM_QUERYENDSESSION, 0), 1);
    assert_eq!(std::fs::read(dest.join("item_0000.txt")).unwrap(), b"old");
    ops.shutdown();
}

/// The stand-in for the new version only writes down its arguments.
#[test]
fn update_relaunch_passes_the_tabs_on_without_saving_them() {
    let t = RefreshTestApp::new("relaunch", 2);
    let tabs = open_top_and_reopen_tabs(&t, false);
    t.app.state.borrow_mut().switch_to_tab(1);
    let exe = t.root.join("new.cmd");
    std::fs::write(
        &exe,
        "@echo %*> \"%~dp0args.part\"\r\n@ren \"%~dp0args.part\" args.txt\r\n",
    )
    .unwrap();

    let events = Arc::clone(&t.app.state.borrow().install_events);
    events.lock().unwrap().push_back(Ok(exe));
    send(&t, WM_APP_UPDATE_INSTALLED, 0);

    let out = t.root.join("args.txt");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !out.exists() {
        assert!(Instant::now() < deadline, "nothing was started");
        std::thread::sleep(Duration::from_millis(5));
    }
    let args = std::fs::read_to_string(&out).unwrap().replace('"', "");
    let settings = t.root.join("settings.json");
    assert_eq!(
        args.trim(),
        format!(
            "--relaunch --test-settings {} --relaunch-tab {} --relaunch-active-tab {}",
            settings.display(),
            tabs[0],
            tabs[1]
        )
    );
    let saved = saved_settings(&t);
    assert!(saved.last_session_tabs.is_empty());
    assert_ne!(saved.placement.x, i32::MIN);
}

#[test]
fn relaunch_opens_the_tabs_even_if_a_folder_is_gone() {
    let root = std::env::temp_dir().join(format!(
        "lc-relaunch-tabs-{}-{}",
        std::process::id(),
        crate::metrics::qpc_now()
    ));
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let tabs = [&root, &root.join("gone"), &work]
        .map(|p| Location::FsPath(WidePath::from_os_str(p.as_os_str())))
        .to_vec();
    let app = AppWindow::create_and_show(LaunchOptions {
        initial_location: None,
        select_entry: None,
        limits: crate::model::entry::StorageLimits::default(),
        fake_mode: None,
        bench_actions: Vec::new(),
        bench_exit_after_settled_ms: None,
        metrics: None,
        settings_override: Some(root.join("settings.json")),
        theme_override: Some(ThemeKind::Light),
        size_override: Some((900, 600)),
        relaunch_tabs: RelaunchTabs {
            tabs: tabs.clone(),
            active: 2,
        },
        shell_integrations: false,
    })
    .unwrap();
    let t = RefreshTestApp { app, root, work };
    t.pump_until("all tabs", |inner| {
        inner.tabs.iter().all(|tab| tab.pending.is_none())
    });
    let inner = t.app.state.borrow();
    let open: Vec<Location> = inner
        .tabs
        .iter()
        .map(|tab| tab.visible_location().clone())
        .collect();
    assert_eq!(open, tabs);
    assert_eq!(inner.active_tab, 2);
    assert!(inner.tabs[1].error.is_some());
    assert!(inner.tabs[0].committed.is_some() && inner.tabs[2].committed.is_some());
    drop(inner);
}

fn key(name: &str) -> EntryKey {
    EntryKey::from_slice(&name.encode_utf16().collect::<Vec<u16>>())
}

fn shown(inner: &WindowInner) -> &CommittedView {
    inner.active_tab().committed.as_ref().unwrap()
}

#[test]
fn a_change_during_a_refresh_never_shows_a_partial_list_or_loses_the_selection() {
    let t = RefreshTestApp::new("refresh-partial", 12_000);
    let picked = ["item_0002.txt", "item_1500.txt", "item_11999.txt"];
    t.select(&picked);
    let want: HashSet<EntryKey> = picked.iter().copied().map(key).collect();
    let dir = t.work_path();
    std::fs::write(t.work.join("new_a.txt"), b"x").unwrap();
    t.app.state.borrow_mut().handle_watcher_dirty(&dir);
    let mut fewest = usize::MAX;
    let mut notices = 0;
    t.pump_until("both new files", |inner| {
        let view = shown(inner);
        let rows = view.ordered_indices.len();
        let settled = !view.is_streaming && inner.active_tab().pending.is_none();
        fewest = fewest.min(rows);
        // The second file comes once the folder is being read, or at the latest after that.
        let reading = inner
            .refresh
            .as_ref()
            .is_none_or(|r| !r.snapshot.entries.is_empty());
        if reading && notices == 0 {
            std::fs::write(t.work.join("new_b.txt"), b"x").unwrap();
        }
        if (reading || notices > 0) && notices < 5 {
            notices += 1;
            inner.handle_watcher_dirty(&dir);
        }
        rows == 12_002 && settled && !inner.proj_pending && inner.pending_sync.lv_sync.is_none()
    });
    assert_eq!(
        fewest, 12_000,
        "the old list must stay until the new one is ready"
    );
    let inner = t.app.state.borrow();
    assert_eq!(shown(&inner).selected_keys, want);
    assert_eq!(shown(&inner).focused_key, Some(key("item_0002.txt")));
    assert_eq!(
        unsafe { SendMessageW(inner.listview.hwnd, LVM_GETSELECTEDCOUNT, None, None) }.0,
        3
    );
}

#[test]
fn a_worker_makes_the_key_index_and_the_window_does_without_it_until_then() {
    let t = RefreshTestApp::new("key-index", 300);
    t.pump_until("the index", |inner| shown(inner).snapshot.finds_keys_fast());
    let mut inner = t.app.state.borrow_mut();
    let idx = inner.active_tab;
    let mut view = make_test_view(&t.work_path().to_string_lossy(), 5_000, 3);
    view.focused_key = Some(key("item_4999.txt"));
    inner.tabs[idx].committed = Some(view);
    inner.sync_active_view_to_listview(true, false);
    inner.refresh_chrome_only();
    assert!(inner.active_eligibility(false).can_open);
    let status = crate::ui::chrome::format_status_bar(inner.active_tab());
    assert!(status.contains("3 selected (303 B)"), "{status}");
    assert!(!shown(&inner).snapshot.finds_keys_fast());
    shown(&inner).snapshot.build_key_index();
    assert_eq!(
        crate::ui::chrome::format_status_bar(inner.active_tab()),
        status
    );
}

/// What painting only `area` puts on a white window of this size.
fn painted(inner: &WindowInner, area: RECT, w: i32, h: i32) -> Vec<u32> {
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GetDIBits, PatBlt, WHITENESS,
    };
    unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(dc, HGDIOBJ(bitmap.0));
        let _ = PatBlt(dc, 0, 0, w, h, WHITENESS);
        inner.paint_chrome_buffered(dc, &area, w, h);
        let _ = SelectObject(dc, old);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u32; (w * h) as usize];
        let bits = Some(pixels.as_mut_ptr().cast());
        let lines = GetDIBits(dc, bitmap, 0, h as u32, bits, &mut info, DIB_RGB_COLORS);
        assert_eq!(lines, h);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        pixels.iter().map(|p| p & 0xFF_FFFF).collect()
    }
}

#[test]
fn commands_follow_the_selection_and_the_operations_that_run_now() {
    let t = RefreshTestApp::new("eligible", 200);
    std::fs::create_dir_all(t.root.join("dest")).unwrap();
    std::fs::write(t.root.join("dest/item_0007.txt"), b"other").unwrap();
    let mut inner = t.app.state.borrow_mut();
    // Delete, rename and copy to another folder, with these items selected.
    let can = |inner: &mut WindowInner, names: &[&str]| {
        let idx = inner.active_tab;
        let view = inner.tabs[idx].committed.as_mut().unwrap();
        view.selected_keys = names.iter().copied().map(key).collect();
        view.focused_key = names.last().copied().map(key);
        let e = inner.active_eligibility(false);
        (e.can_delete, e.can_rename, e.can_copy_to)
    };
    let (used, free) = ("item_0007.txt", "item_0008.txt");
    assert_eq!(can(&mut inner, &[used]), (true, true, true));
    during_a_copy(&t, &mut inner, r"work\item_0007.txt", "dest", |inner| {
        for _ in 0..2 {
            assert_eq!(can(inner, &[free]), (true, true, true));
            assert_eq!(can(inner, &[used]), (false, false, true));
            assert_eq!(can(inner, &[free, used]), (false, false, true));
        }
        // A second operation counts from the moment it is submitted.
        let second = vec![t.wide(r"work\item_0008.txt")];
        assert!(inner.dispatch_transfer(second, t.wide("dest"), true, None));
        assert_eq!(can(inner, &[free]), (false, false, false));
        assert_eq!(can(inner, &["item_0009.txt"]), (true, true, true));
        inner.ops_sta.as_ref().unwrap().request_cancel();
    });
    assert_eq!(can(&mut inner, &[free, used]), (true, false, true));
    assert_eq!(can(&mut inner, &[used]), (true, true, true));
}

#[test]
fn hovering_repaints_only_the_bar_with_the_highlight() {
    let t = RefreshTestApp::new("hover", 3);
    t.select(&["item_0001.txt"]);
    let mut inner = t.app.state.borrow_mut();
    let (w, h) = (1100, 400);

    inner.compute_chrome_and_tips(w, h);
    let dpi = inner.dpi;
    inner.chrome.set_scroll_top(w, &dpi, true);
    inner.chrome.set_status_action(w, &dpi, Some("Show files"));
    let (top_end, status_start) = (inner.chrome.content_top, inner.chrome.status_top - 1);
    // The list, which is a window of its own, is not painted here.
    let part = |top, bottom| RECT {
        left: 0,
        top,
        right: w,
        bottom,
    };
    let full = part(0, h);
    inner.hover_target = None;
    let plain = painted(&inner, full, w, h);
    let mut targets: Vec<ChromeTarget> = Vec::new();
    for y in (0..top_end).chain(status_start..h).step_by(4) {
        for x in (0..w).step_by(4) {
            if let Some(target) = inner.chrome.hit_test(x, y)
                && !targets.contains(&target)
            {
                targets.push(target);
            }
        }
    }
    for wanted in [
        ChromeTarget::Tab(0),
        ChromeTarget::CmdNewFolder,
        ChromeTarget::StatusAction,
        ChromeTarget::ScrollToTop,
        ChromeTarget::StatusViewDetails,
        ChromeTarget::StatusViewThumbnails,
    ] {
        assert!(targets.contains(&wanted), "{wanted:?} in {targets:?}");
    }
    let mut visible = 0;
    for target in targets {
        inner.pending_sync = PendingWinSync::default();
        inner.set_hover_target(Some(target.clone()));
        let in_status = inner.pending_sync.repaint_status_bar;
        assert_ne!(in_status, inner.pending_sync.repaint_top_bars, "{target:?}");
        assert!(!inner.pending_sync.repaint_main);
        let bar = if in_status {
            part(status_start, h)
        } else {
            part(0, top_end)
        };
        let hovered = painted(&inner, full, w, h);
        let only_bar = painted(&inner, bar, w, h);
        for y in 0..h {
            let row = (y * w) as usize..((y + 1) * w) as usize;
            if (bar.top..bar.bottom).contains(&y) {
                assert!(hovered[row.clone()] == only_bar[row], "{target:?} row {y}");
            } else {
                assert!(
                    hovered[row.clone()] == plain[row.clone()],
                    "{target:?} row {y}"
                );
                assert!(
                    only_bar[row].iter().all(|&p| p == 0xFF_FFFF),
                    "{target:?} row {y}"
                );
            }
        }
        visible += usize::from(hovered != plain);
        inner.set_hover_target(None);
        assert_eq!(inner.pending_sync.repaint_status_bar, in_status);
    }
    assert!(visible > 10, "{visible}");
    // From one bar to the other, both change.
    inner.set_hover_target(Some(ChromeTarget::StatusAction));
    inner.pending_sync = PendingWinSync::default();
    inner.set_hover_target(Some(ChromeTarget::NavUp));
    assert!(inner.pending_sync.repaint_status_bar && inner.pending_sync.repaint_top_bars);
}

fn refresh_is_over(inner: &WindowInner) -> bool {
    inner.refresh.is_none()
        && !inner.active_tab().last_dirty
        && inner.active_tab().pending.is_none()
        && !shown(inner).is_streaming
        && !inner.proj_pending
        && inner.pending_sync.lv_sync.is_none()
}

impl RefreshTestApp {
    /// Waits for the file worker and handles its results without window messages, so that no
    /// dialog opens. Returns the text of the error that the user would see.
    fn finish_ops(&self, inner: &mut WindowInner) -> Option<String> {
        finish_file_worker(inner);
        match inner.deferred_ui.take() {
            Some(DeferredUiAction::MessageError { msg, .. }) => Some(msg),
            Some(_) => panic!("expected an error message or nothing"),
            None => None,
        }
    }

    fn undo(&self, inner: &mut WindowInner) -> Option<String> {
        inner.perform_undo();
        self.finish_ops(inner)
    }

    fn redo(&self, inner: &mut WindowInner) -> Option<String> {
        inner.perform_redo();
        self.finish_ops(inner)
    }

    fn wide(&self, rel: &str) -> WidePath {
        WidePath::from_os_str(self.root.join(rel).as_os_str())
    }

    fn read(&self, rel: &str) -> Option<String> {
        std::fs::read_to_string(self.root.join(rel)).ok()
    }

    /// Records the creation of folder `older`, as the step below the one that is tested.
    fn push_older_step(&self, inner: &mut WindowInner) {
        let path = create_new_folder(&self.work_path(), "older").unwrap();
        let identity = capture_file_identity(&path);
        inner.undo_stack.push(UndoOp::NewFolder { path, identity });
    }

    /// Moves files that hold their own name from `work` to a new folder `dest`.
    fn move_to_dest(&self, inner: &mut WindowInner, names: &[&str]) {
        std::fs::create_dir(self.root.join("dest")).unwrap();
        let sources = names
            .iter()
            .map(|n| {
                std::fs::write(self.work.join(n), n).unwrap();
                self.wide(&format!("work/{n}").replace('/', "\\"))
            })
            .collect();
        assert!(inner.dispatch_transfer(sources, self.wide("dest"), true, None));
        assert_eq!(self.finish_ops(inner), None);
    }
}

#[test]
fn bl067_undo_of_a_move_does_what_it_can_and_does_not_block_older_steps() {
    let t = RefreshTestApp::new("undo-partial", 0);
    let mut inner = t.app.state.borrow_mut();
    t.push_older_step(&mut inner);
    t.move_to_dest(&mut inner, &["a.txt", "b.txt", "c.txt"]);
    // "b" is gone and "c" is another file now.
    std::fs::remove_file(t.root.join("dest/b.txt")).unwrap();
    std::fs::rename(t.root.join("dest/c.txt"), t.root.join("dest/c_old.txt")).unwrap();
    std::fs::write(t.root.join("dest/c.txt"), "foreign").unwrap();

    let msg = t.undo(&mut inner).expect("the user must be told");
    assert!(msg.contains("b.txt") && msg.contains("c.txt"), "{msg}");
    assert_eq!(t.read("work/a.txt").as_deref(), Some("a.txt"));
    assert_eq!(t.read("dest/c.txt").as_deref(), Some("foreign"));
    assert_eq!(t.read("work/c.txt"), None);

    // Nothing is left of the step, so the older one is next.
    assert_eq!(t.undo(&mut inner), None);
    assert!(!t.work.join("older").exists());
    // Both can be redone, the move for the item that came back.
    assert_eq!(t.redo(&mut inner), None);
    assert!(t.work.join("older").is_dir());
    assert_eq!(t.redo(&mut inner), None);
    assert_eq!(t.read("dest/a.txt").as_deref(), Some("a.txt"));
    assert_eq!(t.read("dest/c.txt").as_deref(), Some("foreign"));
    assert_eq!(t.undo(&mut inner), None);
    assert_eq!(t.read("work/a.txt").as_deref(), Some("a.txt"));
}

#[test]
fn bl067_a_taken_place_is_never_replaced_and_blocks_older_steps_only_once() {
    let t = RefreshTestApp::new("undo-taken", 0);
    let mut inner = t.app.state.borrow_mut();
    t.push_older_step(&mut inner);
    t.move_to_dest(&mut inner, &["a.txt"]);
    std::fs::write(t.work.join("a.txt"), "newer").unwrap();
    let msg = t.undo(&mut inner).unwrap();
    assert!(msg.contains("already exists"), "{msg}");
    assert_eq!(inner.undo_stack.undo_len(), 2, "it can be tried again");
    let msg = t.undo(&mut inner).unwrap();
    assert!(msg.contains("removed from the history"), "{msg}");
    assert_eq!(t.read("work/a.txt").as_deref(), Some("newer"));
    assert_eq!(t.read("dest/a.txt").as_deref(), Some("a.txt"));
    assert_eq!(t.undo(&mut inner), None);
    assert!(!t.work.join("older").exists());
}

#[test]
fn bl067_undo_of_a_multi_rename_skips_replaced_items() {
    let t = RefreshTestApp::new("undo-batch", 0);
    let mut inner = t.app.state.borrow_mut();
    for n in ["a1", "b1"] {
        std::fs::write(t.work.join(n), n).unwrap();
    }
    let dir = t.work_path();
    inner.undo_stack.push(UndoOp::BatchRename {
        items: vec![("a".into(), "a1".into()), ("b".into(), "b1".into())],
        identities: ["a1", "b1"]
            .map(|n| capture_file_identity(&t.wide(&format!("work\\{n}"))))
            .to_vec(),
        dir,
    });
    std::fs::remove_file(t.work.join("b1")).unwrap();
    std::fs::write(t.work.join("b1"), "foreign").unwrap();
    std::fs::write(t.work.join("keeps the old file id busy"), "").unwrap();
    let msg = t.undo(&mut inner).expect("the user must be told");
    assert!(msg.contains("b1"), "{msg}");
    assert_eq!(t.read("work/a").as_deref(), Some("a1"));
    assert_eq!(t.read("work/b1").as_deref(), Some("foreign"));
    assert_eq!(inner.undo_stack.undo_len(), 0);
    assert_eq!(t.redo(&mut inner), None);
    assert_eq!(t.read("work/a1").as_deref(), Some("a1"));
}

#[test]
fn bl067_a_rename_ended_with_tab_can_be_undone() {
    let t = RefreshTestApp::new("undo-tab", 2);
    t.select(&["item_0000.txt"]);
    let mut inner = t.app.state.borrow_mut();
    inner.begin_inline_rename();
    assert!(inner.inline_mode.is_some());
    set_window_text_str(inner.edit_inline, "renamed.txt");
    inner.commit_inline_rename_and_advance_inner(true);
    assert!(t.work.join("renamed.txt").exists());
    assert_eq!(inner.undo_stack.undo_len(), 1);
    inner.inline_mode = None;
    assert_eq!(t.undo(&mut inner), None);
    assert!(t.work.join("item_0000.txt").exists());
    assert!(!t.work.join("renamed.txt").exists());
}

#[test]
fn bl067_the_next_step_waits_for_a_queued_one() {
    let t = RefreshTestApp::new("undo-queued", 0);
    let mut inner = t.app.state.borrow_mut();
    t.push_older_step(&mut inner);
    t.move_to_dest(&mut inner, &["a.txt"]);
    inner.perform_undo();
    // Its result is not handled yet, whether or not the worker is done.
    inner.perform_undo();
    assert_eq!(inner.undo_stack.undo_len(), 1);
    assert_eq!(inner.pending_op_meta.len(), 1);
    inner.perform_redo();
    assert!(t.work.join("older").is_dir());
    assert_eq!(inner.undo_stack.undo_len(), 1);
    assert_eq!(t.finish_ops(&mut inner), None);
    assert_eq!(t.read("work/a.txt").as_deref(), Some("a.txt"));
    assert_eq!(inner.undo_stack.redo_len(), 1);
    assert_eq!(t.undo(&mut inner), None);
    assert!(!t.work.join("older").exists());
}

/// Runs `check` while a copy into `dest` is held back at its name conflict, then ends it.
fn during_a_copy(
    t: &RefreshTestApp,
    inner: &mut WindowInner,
    source: &str,
    dest: &str,
    check: impl FnOnce(&mut WindowInner),
) {
    assert!(inner.dispatch_transfer(vec![t.wide(source)], t.wide(dest), false, None));
    let ctrl = inner.ops_sta.as_ref().unwrap().active_transfer().unwrap();
    let deadline = Instant::now() + 3 * REFRESH_WAIT_MAX;
    while ctrl.take_pending_conflict().is_none() {
        assert!(Instant::now() < deadline, "no conflict question");
        std::thread::sleep(Duration::from_millis(1));
    }
    check(inner);
    ctrl.request_cancel();
    while inner.ops_is_busy() {
        std::thread::sleep(Duration::from_millis(1));
    }
    inner.handle_ops_done();
    inner.deferred_ui = None;
}

#[test]
fn bl093_undo_and_redo_are_refused_while_an_operation_uses_the_same_folders() {
    let t = RefreshTestApp::new("undo-inflight", 0);
    let mut inner = t.app.state.borrow_mut();
    for d in ["src\\X", "dest\\X", "origin"] {
        std::fs::create_dir_all(t.root.join(d)).unwrap();
    }
    std::fs::write(t.root.join("src\\X\\new.txt"), "new").unwrap();
    let id = |rel: &str| capture_file_identity(&t.wide(rel));
    std::fs::write(t.root.join("dest\\r2"), "r").unwrap();
    // Each step uses the folder that the copy goes into, one of its parents, or its source.
    let steps = |name: &str| match name {
        "move" => UndoOp::Move {
            items: vec![(t.wide("origin\\X"), t.wide("dest\\X"))],
            identities: vec![id("dest\\X")],
        },
        "move of the destination" => UndoOp::Move {
            items: vec![(t.wide("origin\\dest"), t.wide("dest"))],
            identities: vec![id("dest")],
        },
        "rename of the source" => UndoOp::Rename {
            dir: t.wide("src"),
            old_name: "older".into(),
            new_name: "X".into(),
            identity: id("src\\X"),
        },
        "multi-rename of the destination" => UndoOp::BatchRename {
            dir: WidePath::from_os_str(t.root.as_os_str()),
            items: vec![("d1".into(), "dest".into())],
            identities: vec![id("dest")],
        },
        "new folder" => UndoOp::NewFolder {
            path: t.wide("dest\\X"),
            identity: id("dest\\X"),
        },
        "delete" => UndoOp::Recycle {
            pairs: vec![(t.wide("dest\\X\\a.txt"), WidePath::from_slice(&[]))],
            identities: Vec::new(),
        },
        _ => panic!("no such step"),
    };
    let names = [
        "move",
        "move of the destination",
        "rename of the source",
        "multi-rename of the destination",
        "new folder",
        "delete",
    ];
    during_a_copy(&t, &mut inner, "src\\X", "dest", |inner| {
        for name in names {
            for is_undo in [true, false] {
                inner.undo_stack.clear();
                inner.status_banner_notice = None;
                if is_undo {
                    inner.undo_stack.push(steps(name));
                    inner.perform_undo();
                } else {
                    inner.undo_stack.push_redo(steps(name));
                    inner.perform_redo();
                }
                let tag = format!("{name}, undo: {is_undo}");
                let notice = inner.status_banner_notice.take().unwrap_or_default();
                assert!(notice.contains("same files"), "{tag}: {notice}");
                assert!(!inner.is_history_step_pending(), "{tag}");
                let left = (inner.undo_stack.undo_len(), inner.undo_stack.redo_len());
                assert_eq!(left, if is_undo { (1, 0) } else { (0, 1) }, "{tag}");
                assert!(t.root.join("dest\\X").is_dir(), "{tag}");
                assert!(t.root.join("src\\X\\new.txt").is_file(), "{tag}");
            }
        }
        // A step elsewhere is not held up.
        inner.undo_stack.clear();
        let dir = create_new_folder(&t.work_path(), "elsewhere").unwrap();
        inner.undo_stack.push(UndoOp::NewFolder {
            identity: capture_file_identity(&dir),
            path: dir,
        });
        inner.perform_undo();
        assert!(inner.is_history_step_pending());
        // Used once the copy is over.
        inner.undo_stack.push(steps("move"));
    });
    assert_eq!(t.undo(&mut inner), None);
    assert!(t.root.join("origin\\X").is_dir());
    assert!(!t.work.join("elsewhere").exists());
}

#[test]
fn bl093_undo_waits_for_the_result_of_a_merge_that_just_finished() {
    let t = RefreshTestApp::new("undo-merged", 0);
    let mut inner = t.app.state.borrow_mut();
    for d in ["src\\X", "dest\\X", "origin"] {
        std::fs::create_dir_all(t.root.join(d)).unwrap();
    }
    std::fs::write(t.root.join("src\\X\\new.txt"), "new").unwrap();
    inner.undo_stack.push(UndoOp::Move {
        items: vec![(t.wide("origin\\X"), t.wide("dest\\X"))],
        identities: vec![capture_file_identity(&t.wide("dest\\X"))],
    });
    assert!(inner.dispatch_transfer(vec![t.wide("src\\X")], t.wide("dest"), false, None));
    let ops = Arc::clone(inner.ops_sta.as_ref().unwrap());
    let ctrl = ops.active_transfer().unwrap();
    let deadline = Instant::now() + 3 * REFRESH_WAIT_MAX;
    while ctrl.take_pending_conflict().is_none() {
        assert!(Instant::now() < deadline, "no conflict question");
        std::thread::sleep(Duration::from_millis(1));
    }
    ctrl.resolve_conflict(crate::shell::transfer::ConflictDecision {
        resolution: crate::shell::transfer::ConflictResolution::Replace,
        apply_all: false,
    });
    while ops.is_busy() {
        assert!(Instant::now() < deadline, "the copy did not finish");
        std::thread::sleep(Duration::from_millis(1));
    }
    inner.perform_undo();
    assert_eq!(inner.undo_stack.undo_len(), 1);
    assert_eq!(t.finish_ops(&mut inner), None);
    assert_eq!(inner.undo_stack.undo_len(), 0, "a merge clears the history");
    assert_eq!(t.read("dest\\X\\new.txt").as_deref(), Some("new"));
}

#[test]
fn bl099_an_elevated_copy_or_move_clears_the_undo_history() {
    let t = RefreshTestApp::new("undo-elevated", 0);
    let mut inner = t.app.state.borrow_mut();
    let failed = |nothing_started| {
        Err(ElevatedFailure {
            message: "Operation was cancelled.".to_string(),
            nothing_started,
        })
    };
    for (verb, result, clears) in [
        (ElevatedVerb::Move, Ok(()), true),
        (ElevatedVerb::Move, failed(false), true),
        (ElevatedVerb::Move, failed(true), false),
        (ElevatedVerb::Copy, Ok(()), true),
        (ElevatedVerb::Copy, failed(false), true),
        (ElevatedVerb::Copy, failed(true), false),
        (ElevatedVerb::Delete, Ok(()), false),
    ] {
        let tag = format!("{verb:?} {result:?}");
        let is_ok = result.is_ok();
        let _ = std::fs::remove_dir_all(t.root.join("dest"));
        let _ = std::fs::remove_dir_all(t.work.join("older"));
        inner.undo_stack.clear();
        t.move_to_dest(&mut inner, &["a.txt"]);
        t.push_older_step(&mut inner);
        assert_eq!(t.undo(&mut inner), None);
        // One queued undo, and one move that finished while administrator rights were used.
        inner.perform_undo();
        std::fs::write(t.work.join("b.txt"), "b").unwrap();
        assert!(inner.dispatch_transfer(vec![t.wide("work\\b.txt")], t.wide("dest"), true, None));
        inner.finish_elevated_op(verb, result);
        let msg = match inner.deferred_ui.take() {
            Some(DeferredUiAction::MessageError { msg, .. }) => msg,
            _ => inner.status_banner_notice.clone().unwrap_or_default(),
        };
        assert_eq!(msg.contains("cancelled"), !is_ok, "{tag}: {msg}");
        assert_eq!(
            msg.contains("undo steps were cleared"),
            clears,
            "{tag}: {msg}"
        );
        assert_eq!(t.finish_ops(&mut inner), None);
        let left = (inner.undo_stack.undo_len(), inner.undo_stack.redo_len());
        // Without the clearing, the finished move is a step, and as a new one it ends all redo.
        assert_eq!(left, if clears { (0, 0) } else { (1, 0) }, "{tag}");
        // Steps that are made afterwards count again.
        let len = inner.undo_stack.undo_len();
        t.push_older_step(&mut inner);
        std::fs::write(t.work.join("c.txt"), "c").unwrap();
        assert!(inner.dispatch_transfer(vec![t.wide("work\\c.txt")], t.wide("dest"), true, None));
        assert_eq!(t.finish_ops(&mut inner), None);
        assert_eq!(inner.undo_stack.undo_len(), len + 2, "{tag}");
    }
}

#[test]
fn bl080_a_step_is_checked_when_it_runs_and_holds_back_the_next_one() {
    let t = RefreshTestApp::new("undo-late", 0);
    let mut inner = t.app.state.borrow_mut();
    std::fs::create_dir_all(t.root.join("src\\X")).unwrap();
    std::fs::create_dir_all(t.root.join("dest\\X")).unwrap();
    let id = |rel: &str| capture_file_identity(&t.wide(rel));
    let replace = |rel: &str| {
        std::fs::rename(t.root.join(rel), t.root.join(format!("{rel}.old"))).unwrap();
        std::fs::write(t.root.join(rel), "foreign").unwrap();
    };
    // Each case: the step, what the user does while it waits, and what must be left after it.
    for case in ["new file", "new folder", "multi-rename", "move"] {
        t.push_older_step(&mut inner);
        let (step, file) = match case {
            "new file" => {
                let path = create_new_text_file(&t.work_path()).unwrap();
                let step = UndoOp::NewFile {
                    stamp: capture_file_stamp(&path),
                    path: path.clone(),
                    contents: None,
                };
                (step, format!("work\\{}", path.display_name()))
            }
            "new folder" => {
                let path = create_new_folder(&t.work_path(), "made").unwrap();
                let identity = capture_file_identity(&path);
                (UndoOp::NewFolder { path, identity }, "work\\made\\f".into())
            }
            "multi-rename" => {
                std::fs::write(t.work.join("b.txt"), "b").unwrap();
                let step = UndoOp::BatchRename {
                    dir: t.work_path(),
                    items: vec![("a.txt".into(), "b.txt".into())],
                    identities: vec![id("work\\b.txt")],
                };
                (step, "work\\b.txt".into())
            }
            _ => {
                std::fs::write(t.work.join("m.txt"), "m").unwrap();
                let step = UndoOp::Move {
                    items: vec![(t.wide("m.txt"), t.wide("work\\m.txt"))],
                    identities: vec![id("work\\m.txt")],
                };
                (step, "work\\m.txt".into())
            }
        };
        inner.undo_stack.push(step);
        during_a_copy(&t, &mut inner, "src\\X", "dest", |inner| {
            inner.perform_undo();
            assert!(inner.is_history_step_pending(), "{case}");
            match case {
                "new file" | "new folder" => std::fs::write(t.root.join(&file), "foreign").unwrap(),
                _ => replace(&file),
            }
            // Neither the next undo nor a redo may overtake it.
            inner.undo_stack.push_redo(UndoOp::NewFolder {
                path: t.wide("work\\redone"),
                identity: None,
            });
            for is_undo in [true, false] {
                inner.status_banner_notice = None;
                if is_undo {
                    inner.perform_undo();
                } else {
                    inner.perform_redo();
                }
                let notice = inner.status_banner_notice.take().unwrap_or_default();
                assert!(notice.contains("current undo or redo"), "{case}: {notice}");
            }
            inner.undo_stack.pop_redo();
            assert_eq!(inner.undo_stack.undo_len(), 1, "{case}");
        });
        assert_eq!(t.read(&file).as_deref(), Some("foreign"), "{case}");
        assert!(!t.root.join("work\\redone").exists(), "{case}");
        assert!(!t.root.join("m.txt").exists() && !t.work.join("a.txt").exists());
        // The refused step is gone, and the older one works.
        assert_eq!(inner.undo_stack.undo_len(), 1, "{case}");
        assert_eq!(inner.undo_stack.redo_len(), 0, "{case}");
        assert_eq!(t.undo(&mut inner), None, "{case}");
        assert!(!t.work.join("older").exists(), "{case}");
    }
}

fn selection(inner: &WindowInner) -> Vec<String> {
    let mut names: Vec<String> = shown(inner)
        .selected_keys
        .iter()
        .map(|k| String::from_utf16_lossy(k.as_slice()))
        .collect();
    names.sort();
    names
}

#[test]
fn bl080_renamed_and_returned_items_are_selected_after_undo_and_redo() {
    let t = RefreshTestApp::new("undo-select", 4);
    let names = |new: &str| [0, 2].map(|i| format!("{new}_{i:04}.txt"));
    let dir = t.work_path();
    let pairs: Vec<_> = std::iter::zip(names("item"), names("new")).collect();
    let settle = |what: &str, want: &[String]| {
        t.pump_until(what, |inner| {
            assert!(inner.deferred_ui.is_none());
            refresh_is_over(inner) && inner.pending_op_meta.is_empty() && selection(inner) == want
        });
    };
    // Finishes the operation without window messages, because an error would open a dialog.
    let act = |what: &dyn Fn(&mut WindowInner)| {
        let mut inner = t.app.state.borrow_mut();
        what(&mut inner);
        assert_eq!(t.finish_ops(&mut inner), None);
    };
    t.select(&["item_0000.txt", "item_0002.txt"]);
    let paths = names("item").map(|n| t.wide(&format!("work\\{n}")));
    act(&|inner| {
        inner.dispatch_multi_rename(&dir, &pairs, ChosenItems::read(paths.to_vec()));
    });
    settle("the rename", &names("new"));
    act(&|inner| {
        inner.perform_undo();
        // As after a refresh that already shows the new names.
        let idx = inner.active_tab;
        let view = inner.tabs[idx].committed.as_mut().unwrap();
        view.selected_keys.clear();
        inner.sync_active_view_to_listview(true, false);
    });
    settle("the undone rename", &names("item"));
    assert_eq!(
        shown(&t.app.state.borrow()).focused_key,
        Some(key("item_0000.txt"))
    );
    act(&|inner| inner.perform_redo());
    settle("the repeated rename", &names("new"));

    // A single rename.
    {
        let mut inner = t.app.state.borrow_mut();
        std::fs::rename(t.work.join("item_0001.txt"), t.work.join("one.txt")).unwrap();
        let identity = capture_file_identity(&t.wide("work\\one.txt"));
        inner.undo_stack.push(UndoOp::Rename {
            dir: t.work_path(),
            old_name: "item_0001.txt".into(),
            new_name: "one.txt".into(),
            identity,
        });
        inner.start_in_place_refresh(0, true);
    }
    t.pump_until("the single name", |inner| {
        refresh_is_over(inner) && shown(inner).snapshot.find_by_key(&key("one.txt")).is_some()
    });
    t.select(&["one.txt"]);
    act(&|inner| inner.perform_undo());
    settle("the undone single rename", &["item_0001.txt".to_string()]);

    // Items that come back, with nothing selected.
    t.select(&[]);
    std::fs::create_dir(t.root.join("dest")).unwrap();
    act(&|inner| {
        let sources = vec![t.wide("work\\item_0001.txt"), t.wide("work\\item_0003.txt")];
        assert!(inner.dispatch_transfer(sources, t.wide("dest"), true, None));
    });
    t.pump_until("the move", |inner| {
        refresh_is_over(inner)
            && inner.pending_op_meta.is_empty()
            && shown(inner).ordered_indices.len() == 2
    });
    act(&|inner| inner.perform_undo());
    let back = ["item_0001.txt", "item_0003.txt"].map(String::from);
    settle("the undone move", &back);
}

/// Administrator rights would be used by path only, on whatever is there by then.
#[test]
fn bl067_a_denied_undo_or_redo_is_not_offered_to_the_administrator() {
    let t = RefreshTestApp::new("undo-denied", 0);
    let mut inner = t.app.state.borrow_mut();
    let ops = inner.ensure_ops_sta();
    let path = t.wide("work\\a.txt");
    let new_file = UndoOp::NewFile {
        path: path.clone(),
        stamp: None,
        contents: None,
    };
    let delete = UndoOp::Recycle {
        pairs: vec![(
            path.clone(),
            WidePath::from_str_lossless(r"C:\nobin\$R1.txt"),
        )],
        identities: vec![None],
    };
    for (id, transition) in [
        (901, PendingUndoTransition::Undo(new_file)),
        (902, PendingUndoTransition::Redo(delete)),
    ] {
        let kept_selection = Some(inner.keep_selection());
        inner.pending_op_meta.insert(
            id,
            PendingOpMeta {
                sources: vec![path.clone()],
                dest: None,
                suppress_undo: true,
                undo_transition: Some(transition),
                kept_selection,
            },
        );
        ops.push_result(crate::shell::ops_sta::WriteResult {
            operation_id: id,
            verb: WriteVerb::Recycle,
            outcomes: vec![ItemOutcome {
                source: path.to_string_lossy(),
                destination: None,
                status: ItemStatus::Failed(0x8007_0005_u32 as i32),
            }],
            aborted: false,
            affected_locations: Vec::new(),
            error_message: None,
            completed_pairs: Vec::new(),
            identities: Vec::new(),
            archive_password_needed: None,
            recycle_vetoed: Vec::new(),
            merged_into_existing: false,
            child_problems: Default::default(),
            refusal: None,
        });
        let msg = t.finish_ops(&mut inner).expect("the user must be told");
        assert!(msg.contains("a.txt"), "{msg}");
    }
}

/// The user chose the items before a dialog, and one of them is another file by now.
#[test]
fn bl080_items_that_changed_while_a_dialog_was_open_are_left_alone() {
    let t = RefreshTestApp::new("chosen", 3);
    let mut inner = t.app.state.borrow_mut();
    std::fs::create_dir(t.root.join("dest")).unwrap();
    let names = ["item_0000.txt", "item_0001.txt", "item_0002.txt"];
    let paths = names.map(|n| t.wide(&format!("work\\{n}")));
    let choose = || {
        let chosen = ChosenItems::read(paths.to_vec());
        // The dialog is open for longer than this takes.
        chosen.identity(&paths[0]);
        chosen
    };
    let pairs = names.map(|n| (n.to_string(), format!("new_{n}")));

    let chosen = choose();
    std::fs::rename(t.work.join(names[1]), t.root.join("original")).unwrap();
    std::fs::write(t.work.join(names[1]), "foreign").unwrap();
    let refused = |inner: &mut WindowInner, what: &str| {
        let msg = t.finish_ops(inner).expect("the user must be told");
        assert!(
            msg.contains("was replaced after selection"),
            "{what}: {msg}"
        );
        assert!(!inner.undo_stack.can_undo(), "{what}");
        assert_eq!(std::fs::read_dir(t.root.join("dest")).unwrap().count(), 0);
        for n in names {
            assert!(t.work.join(n).is_file(), "{what}: {n}");
        }
    };
    for is_move in [true, false] {
        let dest = t.wide("dest");
        let items = Some(chosen.clone());
        inner.dispatch_checked_transfer(paths.to_vec(), dest, is_move, None, items);
        refused(&mut inner, "transfer");
    }
    inner.dispatch_multi_rename(&t.work_path(), &pairs, chosen);
    refused(&mut inner, "rename");

    // Unchanged items go through, and a move can be undone.
    inner.dispatch_multi_rename(&t.work_path(), &pairs, choose());
    assert_eq!(t.finish_ops(&mut inner), None);
    assert_eq!(
        t.read("work\\new_item_0001.txt").as_deref(),
        Some("foreign")
    );
    assert_eq!(t.undo(&mut inner), None);
    let items = Some(choose());
    inner.dispatch_checked_transfer(paths.to_vec(), t.wide("dest"), true, None, items);
    assert_eq!(t.finish_ops(&mut inner), None);
    assert_eq!(t.read("dest\\item_0001.txt").as_deref(), Some("foreign"));
    assert_eq!(t.undo(&mut inner), None);
    assert_eq!(t.read("work\\item_0001.txt").as_deref(), Some("foreign"));
}

/// Delete would act on items that are selected again behind the user's back.
#[test]
fn bl080_items_deselected_while_a_step_waits_are_not_selected_again() {
    let t = RefreshTestApp::new("undo-deselect", 4);
    let act = |what: &dyn Fn(&mut WindowInner), selected_meanwhile: &[&str]| {
        let mut inner = t.app.state.borrow_mut();
        what(&mut inner);
        let idx = inner.active_tab;
        let view = inner.tabs[idx].committed.as_mut().unwrap();
        view.selected_keys = selected_meanwhile.iter().map(|n| key(n)).collect();
        inner.sync_active_view_to_listview(true, false);
        assert_eq!(t.finish_ops(&mut inner), None);
    };
    let settle = |what: &str, renamed: &str, want: &[&str]| {
        t.pump_until(what, |inner| {
            assert!(inner.deferred_ui.is_none());
            refresh_is_over(inner)
                && inner.pending_op_meta.is_empty()
                && shown(inner).snapshot.find_by_key(&key(renamed)).is_some()
        });
        assert_eq!(selection(&t.app.state.borrow()), want, "{what}");
    };
    let (old, new) = ("item_0000.txt", "new_0000.txt");
    let others = ["item_0001.txt", "item_0002.txt"];
    let pairs = [(old.to_string(), new.to_string())];
    let chosen = ChosenItems::read(vec![t.wide("work\\item_0000.txt")]);
    act(
        &|inner| inner.dispatch_multi_rename(&t.work_path(), &pairs, chosen.clone()),
        &[],
    );
    settle("the rename", new, &[]);

    t.select(&[others[0], others[1], new]);
    act(&|inner| inner.perform_undo(), &[new]);
    settle("only the renamed item is left", old, &[old]);

    t.select(&[old, others[0], others[1]]);
    act(&|inner| inner.perform_redo(), &[others[0]]);
    settle("only another item is left", new, &[others[0]]);

    // The old name is dropped by a refresh, not by the user.
    t.select(&[others[0], others[1], new]);
    act(&|inner| inner.perform_undo(), &others);
    settle("a refresh came first", old, &[old, others[0], others[1]]);
}

/// The worker reports the item that it restored, and nothing about the other one.
#[test]
fn bl080_a_problem_of_a_step_is_shown_whatever_the_totals_say() {
    let t = RefreshTestApp::new("undo-silent", 0);
    let mut inner = t.app.state.borrow_mut();
    let ops = inner.ensure_ops_sta();
    let in_bin = |n: &str| WidePath::from_str_lossless(&format!(r"C:\nobin\{n}"));
    let pairs = vec![
        (t.wide("work\\a.txt"), in_bin("$R1.txt")),
        (t.wide("work\\b.txt"), in_bin("$R2.txt")),
    ];
    let undo = PendingUndoTransition::Undo(UndoOp::Recycle {
        pairs,
        identities: vec![None; 2],
    });
    let meta = PendingOpMeta {
        sources: vec![in_bin("$R1.txt"), in_bin("$R2.txt")],
        dest: None,
        suppress_undo: true,
        undo_transition: Some(undo),
        kept_selection: None,
    };
    inner.pending_op_meta.insert(901, meta);
    ops.push_result(crate::shell::ops_sta::WriteResult {
        operation_id: 901,
        verb: WriteVerb::RestoreRecycle,
        outcomes: vec![ItemOutcome {
            source: in_bin("$R1.txt").to_string_lossy(),
            destination: Some(t.wide("work\\a.txt").to_string_lossy()),
            status: ItemStatus::Completed,
        }],
        aborted: false,
        affected_locations: Vec::new(),
        error_message: None,
        completed_pairs: Vec::new(),
        identities: Vec::new(),
        archive_password_needed: None,
        recycle_vetoed: Vec::new(),
        merged_into_existing: false,
        child_problems: Default::default(),
        refusal: None,
    });
    let msg = t.finish_ops(&mut inner).expect("the user must be told");
    assert!(msg.contains("b.txt") && !msg.contains("a.txt"), "{msg}");
}

#[test]
fn a_refresh_that_finds_nothing_new_leaves_the_list_alone() {
    let t = RefreshTestApp::new("refresh-same", 100);
    let before = Arc::clone(&shown(&t.app.state.borrow()).snapshot);
    t.app.state.borrow_mut().execute_command(Command::Refresh);
    assert!(t.app.state.borrow().refresh.is_some());
    t.pump_until("the refresh", |inner| refresh_is_over(inner));
    let inner = t.app.state.borrow();
    assert!(Arc::ptr_eq(&before, &shown(&inner).snapshot));
}

#[test]
fn sorting_during_a_refresh_applies_to_the_new_listing() {
    let t = RefreshTestApp::new("refresh-sort", 100);
    std::fs::write(t.work.join("zz_biggest.txt"), vec![b'x'; 5000]).unwrap();
    {
        let mut inner = t.app.state.borrow_mut();
        inner.start_in_place_refresh(0, true);
        inner.execute_command(Command::SortBy(SortColumn::Size));
        if shown(&inner).sort.direction == SortDirection::Ascending {
            inner.execute_command(Command::SortBy(SortColumn::Size));
        }
    }
    t.pump_until("the refresh", |inner| refresh_is_over(inner));
    let inner = t.app.state.borrow();
    let view = shown(&inner);
    assert_eq!(view.ordered_indices.len(), 101);
    let first = view.entry_index_at_row(0).unwrap();
    assert_eq!(view.snapshot.entry_key(first), key("zz_biggest.txt"));
}

#[test]
fn changes_soon_after_a_load_are_shown_after_the_wait() {
    let t = RefreshTestApp::new("refresh-wait", 100);
    let tab_id = t.app.state.borrow().active_tab().tab_id;
    std::fs::write(t.work.join("new.txt"), b"x").unwrap();
    let due = Instant::now() + Duration::from_millis(1500);
    {
        let mut inner = t.app.state.borrow_mut();
        inner.refresh_not_before = Some((tab_id, due));
        inner.handle_watcher_dirty(&t.work_path());
        // Unless this thread was held up for so long that the wait is over.
        if Instant::now() < due {
            assert!(inner.refresh.is_none(), "the wait is not over");
            assert!(inner.active_tab().last_dirty);
        }
    }
    t.pump_until("the new file", |inner| {
        shown(inner).ordered_indices.len() == 101
    });
    assert!(Instant::now() >= due);
}

#[test]
fn a_failed_refresh_reports_the_error_and_the_next_one_recovers() {
    let t = RefreshTestApp::new("refresh-fail", 100);
    t.select(&["item_0050.txt"]);
    {
        let mut inner = t.app.state.borrow_mut();
        inner.start_in_place_refresh(0, true);
        let refresh = inner.refresh.as_ref().unwrap();
        let failure = ReadEvent::Failure {
            tab_id: refresh.tab_id | REFRESH_JOB_BIT,
            nav_gen: refresh.generation,
            title: "Access denied".to_string(),
            detail: String::new(),
        };
        inner.handle_job_event(JobEvent::Read(failure));
        assert!(inner.refresh.is_none());
        let error = inner.active_tab().error.as_ref().unwrap();
        assert_eq!(error.title, "Access denied");
        assert_eq!(shown(&inner).ordered_indices.len(), 100);
        inner.execute_command(Command::Refresh);
    }
    t.pump_until("the folder to load again", |inner| {
        inner.active_tab().error.is_none() && refresh_is_over(inner)
    });
    let inner = t.app.state.borrow();
    assert_eq!(shown(&inner).ordered_indices.len(), 100);
    assert_eq!(
        shown(&inner).selected_keys,
        HashSet::from([key("item_0050.txt")])
    );
}

#[test]
fn a_refresh_that_cannot_be_sorted_keeps_the_old_list_and_a_later_one_works() {
    let t = RefreshTestApp::new("refresh-panic", 100);
    t.select(&["item_0050.txt"]);
    std::fs::write(t.work.join("new.txt"), b"x").unwrap();
    // Starts a refresh that waits for its sorted list, and returns the answer of a worker
    // that panicked on it.
    let start = |inner: &mut WindowInner| {
        inner.start_in_place_refresh(0, false);
        inner.request_refresh_projection();
        let refresh = inner.refresh.as_ref().unwrap();
        (refresh.tab_id | REFRESH_JOB_BIT, refresh.generation)
    };
    // `view_rev` counts the requests of one refresh.
    let failed = |tab_id, nav_gen, view_rev| JobEvent::ProjectionFailed {
        tab_id,
        nav_gen,
        view_rev,
    };
    {
        let mut inner = t.app.state.borrow_mut();
        let view_rev = inner.active_tab().view_rev;
        let (job, generation) = start(&mut inner);
        inner.handle_job_event(failed(job, generation - 1, 1));
        assert!(inner.refresh.is_some(), "an older refresh failed");

        inner.handle_job_event(failed(job, generation, 1));
        assert!(inner.refresh.is_none());
        assert!(inner.status_banner_notice.is_some());
        assert!(inner.active_tab().error.is_none());
        assert_eq!(inner.active_tab().view_rev, view_rev);
        let view = shown(&inner);
        assert_eq!(view.ordered_indices.len(), 100);
        assert_eq!(view.selected_keys, HashSet::from([key("item_0050.txt")]));

        // Sorted differently in the meantime: tried again that way instead.
        let (job, generation) = start(&mut inner);
        inner.execute_command(Command::SortBy(SortColumn::Size));
        inner.handle_job_event(failed(job, generation, 1));
        assert!(inner.refresh.is_some());
        inner.handle_job_event(failed(job, generation, 1));
        assert!(inner.refresh.is_some(), "an older request failed");
        inner.handle_job_event(failed(job, generation, 2));
        assert!(inner.refresh.is_none());

        // A change that came in during the failed refresh starts the next one by itself.
        let (job, generation) = start(&mut inner);
        inner.handle_watcher_dirty(&t.work_path());
        inner.handle_job_event(failed(job, generation, 1));
    }
    t.pump_until("the new file", |inner| {
        shown(inner).ordered_indices.len() == 101 && refresh_is_over(inner)
    });
    assert_eq!(
        shown(&t.app.state.borrow()).selected_keys,
        HashSet::from([key("item_0050.txt")])
    );
}

#[test]
fn a_refresh_does_not_stop_the_loading_of_shell_properties() {
    let t = RefreshTestApp::new("refresh-props", 10);
    let column = "System.FileOwner".to_string();
    {
        let mut inner = t.app.state.borrow_mut();
        let mut columns = inner.settings.effective_details_columns();
        columns.push(column.clone());
        inner.apply_details_columns(columns);
        assert!(!inner.shell_prop_pending.is_empty());
        let pending = inner.shell_prop_pending.clone();
        std::fs::write(t.work.join("new.txt"), b"x").unwrap();
        inner.start_in_place_refresh(0, true);
        assert_eq!(inner.shell_prop_pending, pending);
    }
    t.pump_until("the properties of all rows", |inner| {
        let view = shown(inner);
        let needed = [column.clone()];
        view.ordered_indices.len() == 11
            && (0..11).all(|i| {
                let key = thumb_cache_key(view, i);
                inner.listview.has_shell_props_for_key(&key, &needed)
            })
    });
    assert!(t.app.state.borrow().shell_prop_pending.is_empty());
}

#[test]
fn leaving_during_a_refresh_drops_it_and_coming_back_makes_up_for_it() {
    let t = RefreshTestApp::new("refresh-leave", 100);
    t.select(&["item_0050.txt"]);
    let sub = t.root.join("other");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("only.txt"), b"x").unwrap();
    std::fs::write(t.work.join("new.txt"), b"x").unwrap();
    let sub_loc = Location::FsPath(WidePath::from_os_str(sub.as_os_str()));

    // To another tab and back.
    {
        let mut inner = t.app.state.borrow_mut();
        inner.start_in_place_refresh(0, true);
        inner.open_tab(sub_loc.clone(), true);
        assert!(inner.refresh.is_none());
    }
    t.pump_until("the other tab", |inner| {
        inner
            .active_tab()
            .committed
            .as_ref()
            .is_some_and(|v| v.ordered_indices.len() == 1)
            && refresh_is_over(inner)
    });
    t.app.state.borrow_mut().switch_to_tab(0);
    t.pump_until("the first tab", |inner| {
        shown(inner).ordered_indices.len() == 101 && refresh_is_over(inner)
    });
    assert_eq!(
        shown(&t.app.state.borrow()).selected_keys,
        HashSet::from([key("item_0050.txt")])
    );

    // To another folder, given up before it opens: the changed list is still refreshed.
    std::fs::write(t.work.join("newer.txt"), b"x").unwrap();
    {
        let mut inner = t.app.state.borrow_mut();
        inner.start_in_place_refresh(0, true);
        inner.start_navigation(0, sub_loc, None, None);
        assert!(inner.refresh.is_none());
        inner.execute_command(Command::CancelPending);
    }
    t.pump_until("the refresh after cancelling", |inner| {
        shown(inner).ordered_indices.len() == 102 && refresh_is_over(inner)
    });
}

#[test]
fn a_created_item_is_selected_after_the_refresh_unless_the_user_selects_another() {
    let t = RefreshTestApp::new("refresh-reveal", 100);
    t.select(&["item_0050.txt"]);
    let reveal = |name: &str| {
        std::fs::write(t.work.join(name), b"x").unwrap();
        let name: Vec<u16> = name.encode_utf16().collect();
        t.app.state.borrow_mut().reveal_created_or_renamed(
            &t.work_path(),
            &name,
            "Created text file",
        );
    };
    reveal("zz_new.txt");
    // A change notice for the same file must not undo the selection.
    t.app
        .state
        .borrow_mut()
        .handle_watcher_dirty(&t.work_path());
    t.pump_until("the new file", |inner| {
        shown(inner).ordered_indices.len() == 101 && refresh_is_over(inner)
    });
    {
        let inner = t.app.state.borrow();
        assert_eq!(
            shown(&inner).selected_keys,
            HashSet::from([key("zz_new.txt")])
        );
        assert_eq!(shown(&inner).focused_key, Some(key("zz_new.txt")));
        assert!(inner.listview.is_row_visible(100));
    }

    reveal("zzz_newer.txt");
    t.select(&["item_0007.txt"]);
    t.pump_until("the newer file", |inner| {
        shown(inner).ordered_indices.len() == 102 && refresh_is_over(inner)
    });
    assert_eq!(
        shown(&t.app.state.borrow()).selected_keys,
        HashSet::from([key("item_0007.txt")])
    );
}

#[test]
fn a_refresh_waits_for_a_rename_in_progress() {
    let t = RefreshTestApp::new("refresh-rename", 100);
    t.select(&["item_0050.txt"]);
    std::fs::write(t.work.join("new.txt"), b"x").unwrap();
    {
        let mut inner = t.app.state.borrow_mut();
        inner.start_in_place_refresh(0, true);
        inner.begin_inline_rename();
        assert!(inner.inline_mode.is_some());
    }
    t.pump_until("the refresh to end", |inner| inner.refresh.is_none());
    {
        let inner = t.app.state.borrow();
        assert_eq!(shown(&inner).ordered_indices.len(), 100);
        assert!(inner.active_tab().needs_reconcile);
    }
    t.app.cancel_inline_edit();
    t.pump_until("the new file", |inner| {
        shown(inner).ordered_indices.len() == 101
    });
}

fn rows(inner: &WindowInner) -> usize {
    shown(inner).ordered_indices.len()
}

/// Opens another folder with `files` items in a new tab and waits until it is shown.
fn open_other_tab(t: &RefreshTestApp, files: usize) {
    let dir = t.root.join("other");
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..files {
        std::fs::write(dir.join(format!("other_{i:02}.txt")), b"x").unwrap();
    }
    let loc = Location::FsPath(WidePath::from_os_str(dir.as_os_str()));
    t.app.state.borrow_mut().open_tab(loc, true);
    t.pump_until("the other tab", |inner| {
        inner.active_tab().committed.is_some() && rows(inner) == files && refresh_is_over(inner)
    });
}

/// Every queued cut-paste tells its own source, and only if all of its files were moved.
#[test]
fn bl088_each_pasted_cut_reports_to_its_own_source() {
    use crate::shell::clipboard::testing::Source;
    let t = RefreshTestApp::new("queued-cuts", 4);
    std::fs::create_dir(t.root.join("dest")).unwrap();
    let (sources, told): (Vec<_>, Vec<_>) = (0..4).map(|_| Source::create()).unzip();
    let mut sources = sources.into_iter();
    {
        let mut inner = t.app.state.borrow_mut();
        let mut paste = |inner: &mut WindowInner, name: &str| {
            let files = vec![
                t.wide("work")
                    .join_child(&name.encode_utf16().collect::<Vec<_>>()),
            ];
            assert!(inner.dispatch_transfer(files, t.wide("dest"), true, sources.next()));
        };
        // The first stays the active one until all are queued.
        for name in ["item_0000.txt", "gone.txt", "item_0001.txt"] {
            paste(&mut inner, name);
        }
        assert_eq!(inner.pasted_cuts.len(), 3);
        finish_file_worker(&mut inner);
        assert!(inner.pasted_cuts.is_empty());
        inner.deferred_ui = None;

        // A copy never says that the source may delete its files.
        let files = vec![t.wide("work\\item_0002.txt")];
        assert!(inner.dispatch_transfer(files, t.wide("dest"), false, sources.next()));
        finish_file_worker(&mut inner);
    }
    assert!(told.iter().all(|t| t.borrow().is_empty()), "still borrowed");
    finish_pasted_cuts(&t.app.state);
    let moved = [DROPEFFECT_MOVE.0; 2];
    assert_eq!(told[0].borrow()[..], moved);
    assert!(told[1].borrow().is_empty(), "nothing was moved");
    assert_eq!(told[2].borrow()[..], moved);
    assert!(told[3].borrow().is_empty(), "only copied");
}

#[test]
fn bl088_a_prompt_that_closes_leaves_the_one_below_it_open() {
    let t = RefreshTestApp::new("nested-prompt", 0);
    let open = || t.app.state.borrow().in_modal_prompt;
    {
        let _outer = ModalPromptGuard::enter(&t.app.state);
        {
            let _inner = ModalPromptGuard::enter(&t.app.state);
            assert!(open());
        }
        assert!(open(), "the outer prompt is still open");
    }
    assert!(!open());
}

/// Types into the filter box. The timer that applies the text has not run yet.
fn type_filter(t: &RefreshTestApp, text: &str) {
    let edit = t.app.state.borrow().edit_filter;
    set_window_text_str(edit, text);
}

#[test]
fn bl088_filter_text_stays_in_the_tab_it_was_typed_in() {
    let t = RefreshTestApp::new("filter-switch", 20);
    open_other_tab(&t, 5);
    t.app.state.borrow_mut().switch_to_tab(0);
    t.pump_until("the first tab", |inner| {
        rows(inner) == 20 && refresh_is_over(inner)
    });
    let box_text = |inner: &WindowInner| get_window_text_string(inner.edit_filter);

    type_filter(&t, "item_0001");
    {
        let mut inner = t.app.state.borrow_mut();
        assert_eq!(inner.tabs[0].saved_filter, "", "the timer still waits");
        inner.switch_to_tab(1);
        assert_eq!(inner.tabs[0].saved_filter, "item_0001");
        assert_eq!(inner.tabs[1].saved_filter, "");
        assert_eq!(box_text(&inner), "");
        assert!(unsafe { KillTimer(Some(inner.hwnd), IDT_FILTER_DEBOUNCE) }.is_err());
    }
    t.pump_until("the other tab", |inner| {
        rows(inner) == 5 && refresh_is_over(inner)
    });
    t.app.state.borrow_mut().switch_to_tab(0);
    t.pump_until("the filtered tab", |inner| {
        rows(inner) == 1 && refresh_is_over(inner)
    });
    assert_eq!(box_text(&t.app.state.borrow()), "item_0001");

    // A tab that is closed and opened again has it too.
    type_filter(&t, "item_000");
    {
        let mut inner = t.app.state.borrow_mut();
        inner.close_tab(0);
        assert_eq!(inner.active_tab().saved_filter, "");
        inner.reopen_closed_tab();
        assert_eq!(inner.active_tab().saved_filter, "item_000");
    }
    t.pump_until("the reopened tab", |inner| {
        inner.active_tab().committed.is_some() && rows(inner) == 10 && refresh_is_over(inner)
    });
}

#[test]
fn bl087_sorting_the_recycle_bin_leaves_the_default_for_folders() {
    let t = RefreshTestApp::new("bin-sort", 1);
    let mut inner = t.app.state.borrow_mut();
    let by_type = SortSpec {
        column: SortColumn::Type,
        direction: default_direction_for_column(SortColumn::Type),
    };
    let before = inner.settings.default_sort;
    assert_ne!(before, by_type);
    // Only the location matters here. The user's real Recycle Bin is not read.
    inner.tabs[0].committed.as_mut().unwrap().location = Location::RecycleBin;
    inner.tabs[0].logical_location = Location::RecycleBin;
    inner.execute_command(Command::SortBy(SortColumn::Type));
    assert_eq!(shown(&inner).sort, by_type);
    assert_eq!(inner.settings.default_sort, before);
    inner.set_sort_direction(by_type.direction.flipped());
    assert_eq!(shown(&inner).sort.direction, by_type.direction.flipped());
    assert_eq!(inner.settings.default_sort, before);
    assert!(!inner.dirty_settings.default_sort);

    let folder = Location::FsPath(t.work_path());
    inner.tabs[0].committed.as_mut().unwrap().location = folder.clone();
    inner.tabs[0].logical_location = folder;
    inner.execute_command(Command::SortBy(SortColumn::Size));
    assert_eq!(inner.settings.default_sort.column, SortColumn::Size);
}

#[test]
fn bl087_a_slow_background_tab_says_that_it_is_loading() {
    let t = RefreshTestApp::new("slow-tab", 1);
    let mut inner = t.app.state.borrow_mut();
    let slow = t.root.join("slow");
    std::fs::create_dir(&slow).unwrap();
    let slow = Location::FsPath(WidePath::from_os_str(slow.as_os_str()));
    inner.fake_target = Some(slow.clone());
    inner.fake_mode = Some(FakeMode::SlowMs(120_000));
    inner.open_tab(slow, false);
    inner.switch_to_tab(1);
    drop(inner);
    flush_win_sync(&t.app.state);
    t.pump_until("the loading state", |inner| {
        let pending = inner.active_tab().pending.as_ref();
        pending.expect("still loading").show_overlay
    });
}

fn set_test_attributes(path: &std::path::Path, attributes: u32) {
    use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW};
    let wide = WidePath::from_os_str(path.as_os_str());
    let text: Vec<u16> = wide.as_slice().iter().copied().chain(Some(0)).collect();
    unsafe { SetFileAttributesW(PCWSTR(text.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(attributes)) }
        .unwrap();
}

#[test]
fn a_refresh_of_an_unchanged_folder_updates_rows_made_for_other_settings() {
    let t = RefreshTestApp::new("refresh-stale", 20);
    let by_size = SortSpec {
        column: SortColumn::Size,
        direction: SortDirection::Descending,
    };
    std::fs::write(t.work.join("item_big.txt"), vec![b'x'; 5000]).unwrap();
    std::fs::write(t.work.join("hidden.txt"), b"x").unwrap();
    set_test_attributes(&t.work.join("hidden.txt"), 0x2);
    t.app.state.borrow_mut().settings.show_hidden = true;
    t.app.state.borrow_mut().apply_visibility_to_all_tabs();
    t.app.state.borrow_mut().start_in_place_refresh(0, true);
    t.pump_until("all files", |inner| {
        rows(inner) == 22 && refresh_is_over(inner)
    });

    // Each change is left without its projection, as if that got lost or failed.
    for what in ["sort", "visibility", "filter"] {
        let want = {
            let mut inner = t.app.state.borrow_mut();
            let view = inner.tabs[0].committed.as_mut().unwrap();
            match what {
                "sort" => view.sort = by_size,
                "visibility" => view.show_hidden = false,
                _ => view.filter_text = "item_0001".into(),
            }
            inner.execute_command(Command::Refresh);
            let view = shown(&inner);
            let filter = view.filter_text.clone();
            build_projection(&view.snapshot, &filter, view.show_hidden, view.sort).0
        };
        t.pump_until("the refresh", |inner| refresh_is_over(inner));
        assert!(
            shown(&t.app.state.borrow()).ordered_indices == want,
            "{what}"
        );
    }
}

#[test]
fn hiding_protected_files_reaches_a_tab_in_the_background() {
    let t = RefreshTestApp::new("refresh-protected", 100);
    set_test_attributes(&t.work.join("item_0001.txt"), 0x2 | 0x4);
    let show = |protected: bool| {
        let mut inner = t.app.state.borrow_mut();
        inner.settings.show_protected_system = protected;
        inner.apply_visibility_to_all_tabs();
    };
    show(true);
    t.app.state.borrow_mut().start_in_place_refresh(0, true);
    t.pump_until("the protected file", |inner| {
        let view = shown(inner);
        refresh_is_over(inner)
            && rows(inner) == 100
            && view
                .snapshot
                .entries
                .iter()
                .any(|e| e.is_protected_system())
    });
    open_other_tab(&t, 1);
    show(false);
    t.app.state.borrow_mut().switch_to_tab(0);
    t.pump_until("the refresh", |inner| refresh_is_over(inner));
    assert_eq!(rows(&t.app.state.borrow()), 99);

    // The sorted rows kept for quick filtering must follow as well.
    show(true);
    t.pump_until("the protected file again", |inner| rows(inner) == 100);
    t.app.state.borrow_mut().apply_filter_text("item".into());
    show(false);
    t.pump_until("the filtered rows", |inner| rows(inner) == 99);
    t.app.state.borrow_mut().apply_filter_text(String::new());
    t.pump_until("the unfiltered rows", |inner| !inner.proj_pending);
    assert_eq!(rows(&t.app.state.borrow()), 99);
}

#[test]
fn a_sort_lost_by_a_tab_switch_is_made_up_for() {
    let t = RefreshTestApp::new("refresh-lost-sort", 300);
    std::fs::write(t.work.join("zz_big.txt"), vec![b'x'; 5000]).unwrap();
    t.app.state.borrow_mut().start_in_place_refresh(0, true);
    t.pump_until("the big file", |inner| {
        rows(inner) == 301 && refresh_is_over(inner)
    });
    t.app
        .state
        .borrow_mut()
        .execute_command(Command::SortBy(SortColumn::Size));
    open_other_tab(&t, 1);
    t.app.state.borrow_mut().switch_to_tab(0);
    t.pump_until("the refresh", |inner| refresh_is_over(inner));
    let inner = t.app.state.borrow();
    let view = shown(&inner);
    assert_eq!(view.sort.column, SortColumn::Size);
    let (want, _) = build_projection(&view.snapshot, "", view.show_hidden, view.sort);
    assert!(view.ordered_indices == want);
}

#[test]
fn refreshing_after_a_failed_filter_applies_it() {
    let t = RefreshTestApp::new("refresh-failed-filter", 100);
    {
        let mut inner = t.app.state.borrow_mut();
        let tab = &mut inner.tabs[0];
        tab.saved_filter = "item_0001".into();
        tab.committed.as_mut().unwrap().filter_text = "item_0001".into();
        let (tab_id, nav_gen, view_rev) = (tab.tab_id, tab.nav_gen, tab.view_rev);
        inner.handle_projection_failed(tab_id, nav_gen, view_rev);
        inner.execute_command(Command::Refresh);
    }
    t.pump_until("the refresh", |inner| refresh_is_over(inner));
    assert_eq!(rows(&t.app.state.borrow()), 1);
}

#[test]
fn a_filter_typed_while_a_new_item_is_awaited_stays() {
    let t = RefreshTestApp::new("refresh-reveal-filter", 100);
    std::fs::write(t.work.join("zz_new.txt"), b"x").unwrap();
    let name: Vec<u16> = "zz_new.txt".encode_utf16().collect();
    {
        let mut inner = t.app.state.borrow_mut();
        inner.reveal_created_or_renamed(&t.work_path(), &name, "Created text file");
        inner.suppress_edit_change = true;
        set_window_text_str(inner.edit_filter, "item_0001");
        inner.suppress_edit_change = false;
        inner.apply_filter_text("item_0001".into());
        inner.execute_command(Command::Refresh);
    }
    t.pump_until("the refresh", |inner| refresh_is_over(inner));
    let inner = t.app.state.borrow();
    assert_eq!(get_window_text_string(inner.edit_filter), "item_0001");
    assert_eq!(inner.active_tab().saved_filter, "item_0001");
    assert_eq!(shown(&inner).filter_text, "item_0001");
    assert_eq!(rows(&inner), 1);
}

#[test]
fn a_dropped_refresh_does_not_select_its_new_item_later() {
    let t = RefreshTestApp::new("refresh-reveal-late", 100);
    std::fs::write(t.work.join("zz_new.txt"), b"x").unwrap();
    let name: Vec<u16> = "zz_new.txt".encode_utf16().collect();
    t.app
        .state
        .borrow_mut()
        .reveal_created_or_renamed(&t.work_path(), &name, "Created text file");
    t.select(&["item_0007.txt"]);
    t.app.state.borrow_mut().begin_inline_rename();
    t.pump_until("the refresh to end", |inner| inner.refresh.is_none());
    t.app.cancel_inline_edit();
    t.pump_until("the new file", |inner| {
        rows(inner) == 101 && refresh_is_over(inner)
    });
    assert_eq!(
        shown(&t.app.state.borrow()).selected_keys,
        HashSet::from([key("item_0007.txt")])
    );
}

#[test]
fn arriving_folder_sizes_do_not_hold_up_a_refresh() {
    let t = RefreshTestApp::new("refresh-sizes", 3000);
    std::fs::write(t.work.join("new.txt"), b"x").unwrap();
    let tab_id = t.app.state.borrow().active_tab().tab_id;
    t.app.state.borrow_mut().start_in_place_refresh(0, true);
    let mut sizes = 0;
    t.pump_until("the new file", |inner| {
        sizes += 1;
        let known = inner.folder_sizes.entry(tab_id).or_default();
        known.insert(key(&format!("folder_{sizes}")), 1);
        rows(inner) == 3001
    });
}

#[test]
fn folder_sizes_that_become_known_during_a_refresh_are_sorted_by() {
    let t = RefreshTestApp::new("refresh-size-sort", 100);
    // A refresh for a change notice could hide that the sizes were missed.
    t.app.state.borrow_mut().watcher = None;
    std::fs::create_dir(t.work.join("folder_a")).unwrap();
    std::fs::create_dir(t.work.join("folder_b")).unwrap();
    {
        let mut inner = t.app.state.borrow_mut();
        inner.execute_command(Command::SortBy(SortColumn::Size));
        assert_eq!(shown(&inner).sort.direction, SortDirection::Descending);
        inner.start_in_place_refresh(0, true);
    }
    t.pump_until("the folders", |inner| {
        rows(inner) == 102 && refresh_is_over(inner)
    });
    std::fs::write(t.work.join("new.txt"), b"x").unwrap();
    {
        let mut inner = t.app.state.borrow_mut();
        // One size is known already, so that the end of the calculation is the only sign that
        // the order is out of date.
        let tab_id = inner.active_tab().tab_id;
        let known = inner.folder_sizes.entry(tab_id).or_default();
        known.insert(key("folder_a"), 10);
        inner.start_in_place_refresh(0, true);
        t.handle_results_until("the folder to be read", &mut inner, |inner| {
            inner.refresh.as_ref().is_some_and(|r| r.projection > 0)
        });
        // The list is being sorted, or the result has not been handled yet. Now the
        // calculation ends.
        assert_eq!(rows(&inner), 102);
        let nav_gen = inner.active_tab().nav_gen;
        inner
            .jobs
            .request_folder_sizes(tab_id, nav_gen, t.work_path(), Vec::new());
        let known = inner.folder_sizes.entry(tab_id).or_default();
        known.insert(key("folder_b"), 20);
        inner.handle_job_event(JobEvent::FolderSizesDone { tab_id, nav_gen });
    }
    t.pump_until("the new file", |inner| rows(inner) == 103);
    let first = |inner: &WindowInner| {
        let view = shown(inner);
        view.snapshot.entry_key(view.entry_index_at_row(0).unwrap())
    };
    assert_eq!(first(&t.app.state.borrow()), key("folder_b"));

    // Sizes known since the rows were made count as well.
    {
        let mut inner = t.app.state.borrow_mut();
        let tab_id = inner.active_tab().tab_id;
        let known = inner.folder_sizes.get_mut(&tab_id).unwrap();
        known.insert(key("folder_a"), 30);
        inner.execute_command(Command::Refresh);
    }
    t.pump_until("the refresh", |inner| refresh_is_over(inner));
    assert_eq!(first(&t.app.state.borrow()), key("folder_a"));
}

#[test]
fn cancelling_a_refresh_keeps_a_change_that_came_in_meanwhile() {
    let t = RefreshTestApp::new("refresh-cancel", 100);
    // Only the notice below may start the refresh that is expected.
    t.app.state.borrow_mut().watcher = None;
    std::fs::write(t.work.join("new.txt"), b"x").unwrap();
    {
        let mut inner = t.app.state.borrow_mut();
        inner.start_in_place_refresh(0, false);
        inner.handle_watcher_dirty(&t.work_path());
        inner.execute_command(Command::CancelPending);
    }
    t.pump_until("the new file", |inner| {
        rows(inner) == 101 && refresh_is_over(inner)
    });
}

#[test]
fn transferred_files_are_shown_over_search_results() {
    // The second file is among the search results as well.
    for name in ["copied.txt", "item_0003.txt"] {
        let t = RefreshTestApp::new("reveal-search", 100);
        {
            let mut inner = t.app.state.borrow_mut();
            inner.settings.search_use_everything_index = false;
            inner.active_tab_mut().search_subfolders = true;
            inner.suppress_edit_change = true;
            set_window_text_str(inner.edit_filter, "item_000");
            inner.suppress_edit_change = false;
            inner.apply_filter_text("item_000".into());
        }
        t.pump_until("the search results", |inner| {
            let tab = inner.active_tab();
            tab.is_showing_search_results() && !tab.search_in_progress && rows(inner) == 10
        });
        flush_win_sync(&t.app.state);
        std::fs::write(t.work.join("copied.txt"), b"x").unwrap();
        t.app
            .state
            .borrow_mut()
            .reveal_transfer_targets(t.work_path(), vec![key(name)]);
        flush_win_sync(&t.app.state);
        t.pump_until("the folder", |inner| {
            refresh_is_over(inner) && !inner.active_tab().is_showing_search_results()
        });
        let inner = t.app.state.borrow();
        assert_eq!(get_window_text_string(inner.edit_filter), "");
        assert_eq!(rows(&inner), 101);
        assert_eq!(shown(&inner).selected_keys, HashSet::from([key(name)]));
        assert!(
            inner.active_tab().saved_base_view.is_none(),
            "the list from before the search must not come back"
        );
    }
}

#[test]
fn rows_sorted_by_forgotten_folder_sizes_are_sorted_again() {
    let t = RefreshTestApp::new("refresh-forgotten-sizes", 5);
    std::fs::create_dir(t.work.join("folder_a")).unwrap();
    std::fs::create_dir(t.work.join("folder_b")).unwrap();
    let other = t.root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let other = Location::FsPath(WidePath::from_os_str(other.as_os_str()));
    let first = |inner: &WindowInner| {
        let view = shown(inner);
        view.snapshot
            .entry_key(view.entry_index_at_row(0).expect("a row"))
    };
    {
        let mut inner = t.app.state.borrow_mut();
        inner.execute_command(Command::SortBy(SortColumn::Size));
        inner.start_in_place_refresh(0, true);
    }
    t.pump_until("the folders", |inner| {
        rows(inner) == 7 && refresh_is_over(inner)
    });
    assert_eq!(first(&t.app.state.borrow()), key("folder_a"));
    for fails in [false, true] {
        {
            let mut inner = t.app.state.borrow_mut();
            let tab_id = inner.active_tab().tab_id;
            let known = inner.folder_sizes.entry(tab_id).or_default();
            known.insert(key("folder_a"), 10);
            known.insert(key("folder_b"), 20);
            inner.request_tab_projection(0);
        }
        t.pump_until("the order by known sizes", |inner| {
            first(inner) == key("folder_b")
        });
        {
            // The sizes are forgotten as soon as another folder is about to open.
            let mut inner = t.app.state.borrow_mut();
            inner.start_navigation(0, other.clone(), None, None);
            if fails {
                let tab = inner.active_tab();
                let failure = ReadEvent::Failure {
                    tab_id: tab.tab_id,
                    nav_gen: tab.nav_gen,
                    title: "Access denied".to_string(),
                    detail: String::new(),
                };
                inner.handle_job_event(JobEvent::Read(failure));
            } else {
                inner.execute_command(Command::CancelPending);
            }
            // The rows cached for quick filtering are in the old order too.
            inner.apply_filter_text("folder".into());
        }
        t.pump_until("the filtered rows", |inner| rows(inner) == 2);
        assert_eq!(first(&t.app.state.borrow()), key("folder_a"), "{fails}");
        {
            let mut inner = t.app.state.borrow_mut();
            inner.apply_filter_text(String::new());
        }
        t.pump_until("all rows", |inner| rows(inner) == 7);
        assert_eq!(first(&t.app.state.borrow()), key("folder_a"), "{fails}");
    }
}

#[test]
fn refreshing_after_a_cancelled_navigation_drops_the_order_by_folder_sizes() {
    let t = RefreshTestApp::new("refresh-size-cancel", 5);
    std::fs::create_dir(t.work.join("folder_a")).unwrap();
    std::fs::create_dir(t.work.join("folder_b")).unwrap();
    let other = t.root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let other = Location::FsPath(WidePath::from_os_str(other.as_os_str()));
    let first = |inner: &WindowInner| {
        let view = shown(inner);
        view.snapshot
            .entry_key(view.entry_index_at_row(0).expect("a row"))
    };
    {
        let mut inner = t.app.state.borrow_mut();
        inner.execute_command(Command::SortBy(SortColumn::Size));
        inner.start_in_place_refresh(0, true);
    }
    t.pump_until("the folders", |inner| {
        rows(inner) == 7 && refresh_is_over(inner)
    });
    {
        let mut inner = t.app.state.borrow_mut();
        let tab_id = inner.active_tab().tab_id;
        let known = inner.folder_sizes.entry(tab_id).or_default();
        known.insert(key("folder_a"), 10);
        known.insert(key("folder_b"), 20);
        inner.request_tab_projection(0);
    }
    t.pump_until("the order by known sizes", |inner| {
        first(inner) == key("folder_b")
    });
    {
        let mut inner = t.app.state.borrow_mut();
        inner.start_navigation(0, other, None, None);
        inner.execute_command(Command::CancelPending);
        inner.execute_command(Command::Refresh);
    }
    t.pump_until("the refresh", |inner| refresh_is_over(inner));
    assert_eq!(first(&t.app.state.borrow()), key("folder_a"));
}

#[test]
fn toggling_hidden_files_in_one_tab_keeps_the_selection_of_another() {
    let t = RefreshTestApp::new("select-tabs", 100);
    t.select(&["item_0050.txt"]);
    open_other_tab(&t, 20);
    t.select(&["other_03.txt"]);
    t.app
        .state
        .borrow_mut()
        .execute_command(Command::ToggleHidden);
    flush_win_sync(&t.app.state);
    t.app.state.borrow_mut().switch_to_tab(0);
    flush_win_sync(&t.app.state);
    t.pump_until("the refresh", |inner| refresh_is_over(inner));
    let inner = t.app.state.borrow();
    assert_eq!(
        shown(&inner).selected_keys,
        HashSet::from([key("item_0050.txt")])
    );
    assert_eq!(shown(&inner).focused_key, Some(key("item_0050.txt")));
}

#[test]
fn leaving_search_results_brings_back_the_selection_of_the_folder() {
    let t = RefreshTestApp::new("select-search", 100);
    t.select(&["item_0050.txt"]);
    {
        let mut inner = t.app.state.borrow_mut();
        inner.settings.search_use_everything_index = false;
        inner.active_tab_mut().search_subfolders = true;
        inner.apply_filter_text("item_002".into());
    }
    t.pump_until("the search results", |inner| {
        let tab = inner.active_tab();
        tab.is_showing_search_results() && !tab.search_in_progress && rows(inner) == 10
    });
    flush_win_sync(&t.app.state);
    t.select(&["item_0023.txt"]);
    {
        let mut inner = t.app.state.borrow_mut();
        // With another sort, the folder's rows have to be made again.
        inner.execute_command(Command::SortBy(SortColumn::Size));
        inner.apply_filter_text(String::new());
        assert!(
            inner.pending_sync.lv_sync.is_some(),
            "the list control still shows the search results"
        );
        inner.execute_command(Command::ToggleHidden);
    }
    flush_win_sync(&t.app.state);
    t.pump_until("the folder", |inner| {
        rows(inner) == 100 && refresh_is_over(inner)
    });
    assert_eq!(
        shown(&t.app.state.borrow()).selected_keys,
        HashSet::from([key("item_0050.txt")])
    );
}

#[test]
fn swapping_a_listing_moves_focus_and_position_off_deleted_items() {
    let mut view = make_test_view(r"C:\Work", 10, 0);
    let mut newer = DirSnapshot::new(Arc::clone(&view.snapshot.parent));
    for i in (0..10).filter(|i| ![3, 6].contains(i)) {
        let name = view.snapshot.name_slice(i).to_vec();
        let mut record = view.snapshot.entries[i];
        record.name_offset = newer.name_arena.len() as u32;
        newer.name_arena.extend_from_slice(&name);
        newer.entries.push(record);
    }
    newer.is_complete = true;
    let (ordered, stats) = build_projection(&newer, "", true, SortSpec::default());
    assert!(!same_listing(&view.snapshot, &newer));
    assert!(same_listing(&newer, &newer.clone()));
    view.focused_key = Some(key("item_0006.txt"));
    view.top_anchor_key = Some(key("item_0003.txt"));
    let newer = Arc::new(newer);
    swap_listing(&mut view, Arc::clone(&newer), ordered, stats);
    assert_eq!(view.top_anchor_key, Some(key("item_0004.txt")));
    assert_eq!(view.focused_key, Some(key("item_0008.txt")));

    let empty = Arc::new(new_snapshot_for(&view.location));
    swap_listing(&mut view, empty, Vec::new(), ProjectionStats::default());
    assert_eq!((&view.focused_key, &view.top_anchor_key), (&None, &None));
}

#[test]
fn deleted_items_do_not_stay_selected() {
    let t = RefreshTestApp::new("refresh-deleted", 100);
    t.select(&["item_0050.txt", "item_0051.txt"]);
    std::fs::remove_file(t.work.join("item_0051.txt")).unwrap();
    t.app.state.borrow_mut().start_in_place_refresh(0, true);
    t.pump_until("the refresh", |inner| {
        shown(inner).ordered_indices.len() == 99 && refresh_is_over(inner)
    });
    assert_eq!(
        shown(&t.app.state.borrow()).selected_keys,
        HashSet::from([key("item_0050.txt")])
    );
}

#[test]
fn a_large_folder_opens_at_the_top() {
    let t = RefreshTestApp::new("open-top", 0);
    let numbers = t.root.join("numbers");
    std::fs::create_dir_all(&numbers).unwrap();
    // On disk 10.txt comes first. Sorted by name, 2.txt does.
    for i in 2..400 {
        std::fs::write(numbers.join(format!("{i}.txt")), b"x").unwrap();
    }
    let target = Location::FsPath(WidePath::from_os_str(numbers.as_os_str()));
    t.app
        .state
        .borrow_mut()
        .start_navigation(0, target, None, None);
    t.pump_until("the folder", |inner| {
        refresh_is_over(inner) && shown(inner).ordered_indices.len() == 398
    });
    let inner = t.app.state.borrow();
    assert_eq!(inner.listview.top_visible_row(), 0);
    assert_eq!(shown(&inner).focused_key, Some(key("2.txt")));
}

/// Starts a rename of `old` and types `new`, without leaving the editor.
fn type_rename(t: &RefreshTestApp, old: &str, new: &str) {
    t.select(&[old]);
    t.app.state.borrow_mut().begin_inline_rename();
    flush_win_sync(&t.app.state);
    let inner = t.app.state.borrow();
    assert!(inner.inline_mode.is_some());
    set_window_text_str(inner.edit_inline, new);
}

#[test]
fn switching_tabs_finishes_a_rename_in_its_own_tab() {
    let t = RefreshTestApp::new("rename-tab", 3);
    let other = t.root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let other_loc = Location::FsPath(WidePath::from_os_str(other.as_os_str()));
    t.app.state.borrow_mut().open_tab(other_loc.clone(), false);

    type_rename(&t, "item_0001.txt", "renamed.txt");
    t.app
        .state
        .borrow_mut()
        .execute_command(Command::SelectTabIndex(1));
    flush_win_sync(&t.app.state);
    assert!(t.work.join("renamed.txt").is_file());
    t.pump_until("the other tab", |inner| {
        assert_eq!(inner.active_tab, 1);
        assert_eq!(*inner.active_tab().visible_location(), other_loc);
        assert!(inner.inline_mode.is_none());
        inner.active_tab().committed.is_some() && refresh_is_over(inner)
    });
    t.app.state.borrow_mut().switch_to_tab(0);
    t.pump_until("the renamed item", |inner| {
        refresh_is_over(inner) && shown(inner).selected_keys == HashSet::from([key("renamed.txt")])
    });

    // A name that cannot be used keeps the tab and the editor, and says why.
    type_rename(&t, "renamed.txt", "bad|name.txt");
    {
        let mut inner = t.app.state.borrow_mut();
        inner.execute_command(Command::SelectTabIndex(1));
        assert_eq!(inner.active_tab, 0);
        assert!(inner.inline_mode.is_some());
        assert!(matches!(
            inner.deferred_ui.take(),
            Some(DeferredUiAction::MessageError { .. })
        ));
        inner.close_other_tabs(1);
        inner.deferred_ui = None;
        assert_eq!(inner.tabs.len(), 2);
    }
    t.app.cancel_inline_edit();
    assert!(t.work.join("renamed.txt").is_file());
}

#[test]
fn cycling_regions_finishes_a_rename() {
    let t = RefreshTestApp::new("rename-region", 3);
    type_rename(&t, "item_0001.txt", "renamed.txt");
    t.app
        .state
        .borrow_mut()
        .execute_command(Command::CycleRegion(false));
    flush_win_sync(&t.app.state);
    assert!(t.work.join("renamed.txt").is_file());
    let inner = t.app.state.borrow();
    assert!(inner.inline_mode.is_none());
    assert!(!is_hwnd_visible(inner.edit_inline));
    assert_eq!(unsafe { GetFocus() }, inner.treeview.hwnd);
}

#[test]
fn an_elevated_move_retries_only_the_denied_items() {
    let t = RefreshTestApp::new("elevated-move", 1);
    let dest = t.root.join("dest");
    std::fs::create_dir(&dest).unwrap();
    std::fs::create_dir(t.work.join("busy")).unwrap();
    // Windows denies access when a folder that holds an open file is moved.
    let _open = std::fs::File::create(t.work.join("busy").join("open.txt")).unwrap();
    let sources: Vec<WidePath> = ["item_0000.txt", "missing.txt", "busy"]
        .iter()
        .map(|n| WidePath::from_os_str(t.work.join(n).as_os_str()))
        .collect();
    let dest = WidePath::from_os_str(dest.as_os_str());
    let mut inner = t.app.state.borrow_mut();
    let ops = inner.ensure_ops_sta();
    let op_id = ops
        .submit(
            WriteVerb::Move,
            sources.clone(),
            Some(dest.clone()),
            false,
            HWND::default(),
        )
        .unwrap();
    inner.pending_op_meta.insert(
        op_id,
        PendingOpMeta {
            sources: sources.clone(),
            dest: Some(dest),
            suppress_undo: false,
            undo_transition: None,
            kept_selection: None,
        },
    );
    let deadline = Instant::now() + 3 * REFRESH_WAIT_MAX;
    while ops.is_busy() {
        assert!(Instant::now() < deadline, "the move did not finish");
        std::thread::sleep(Duration::from_millis(5));
    }
    inner.handle_ops_done();
    // Taken here, so that no dialog opens.
    let Some(DeferredUiAction::ConfirmElevatedRetry { sources: retry, .. }) =
        inner.deferred_ui.take()
    else {
        panic!("no elevated retry was offered");
    };
    assert_eq!(retry, sources[2..]);
}

/// The administrator retry deletes whole folders, so also what the user kept in them.
#[test]
fn bl116_folders_with_kept_items_are_not_retried_as_administrator() {
    use std::os::windows::fs::OpenOptionsExt;
    let t = RefreshTestApp::new("elevated-kept", 0);
    for f in ["mixed/a", "denied/a"] {
        std::fs::create_dir_all(t.work.join(f)).unwrap();
    }
    let used = t.work.join("mixed/used.txt");
    std::fs::write(&used, "keep").unwrap();
    let options = std::fs::File::options().read(true).share_mode(1).clone();
    let lock = options.open(&used).unwrap();
    let denied = ["mixed/a", "denied/a"]
        .map(|f| crate::shell::ops_sta::UnreadableItem::new(&t.work.join(f)));
    let (mixed, plain) = (t.wide(r"work\mixed"), t.wide(r"work\denied"));
    let mut inner = t.app.state.borrow_mut();
    let mut delete = |sources: Vec<WidePath>| {
        let ops = inner.ensure_ops_sta();
        let verb = WriteVerb::PermanentDelete;
        let id = ops
            .submit(verb, sources.clone(), None, false, HWND::default())
            .unwrap();
        inner.pending_op_meta.insert(
            id,
            PendingOpMeta {
                sources,
                dest: None,
                suppress_undo: false,
                undo_transition: None,
                kept_selection: None,
            },
        );
        finish_file_worker(&mut inner);
        // Taken here, so that no dialog opens.
        inner.deferred_ui.take()
    };
    let both = delete(vec![mixed.clone(), plain.clone()]);
    let only_mixed = delete(vec![mixed]);
    let only_plain = delete(vec![plain.clone()]);
    drop((lock, denied));

    let note = left_out_of_retry_note(1);
    let Some(DeferredUiAction::ConfirmElevatedRetry {
        sources, detail, ..
    }) = both
    else {
        panic!("the other folder must still be offered");
    };
    assert_eq!(sources, std::slice::from_ref(&plain));
    assert!(detail.contains(&note), "{detail}");
    let Some(DeferredUiAction::OperationSummary { body, .. }) = only_mixed else {
        panic!("a folder with a kept file was offered");
    };
    assert!(body.contains(&note), "{body}");
    let Some(DeferredUiAction::ConfirmElevatedRetry {
        sources, detail, ..
    }) = only_plain
    else {
        panic!("a folder with only denied items must be offered");
    };
    assert_eq!(sources, [plain]);
    assert!(!detail.contains(&note), "{detail}");
}

#[test]
fn bl116_a_folder_is_not_retried_when_an_item_inside_was_also_selected_and_kept() {
    let outcome = |source: &str, status| ItemOutcome {
        source: source.to_string(),
        destination: None,
        status,
    };
    let denied = ItemStatus::Failed(5);
    let sources: Vec<WidePath> = ["top", "topping", "both", "done", r"both\sub", "list2"]
        .iter()
        .chain(&[
            r"list\in",
            "list",
            r"list\in\deep",
            r"gone\x",
            r"up\list",
            "up",
        ])
        .map(|n| WidePath::from_str_lossless(&format!(r"C:\A\{n}")))
        .collect();
    let mut res = crate::shell::ops_sta::WriteResult {
        operation_id: 1,
        verb: WriteVerb::Recycle,
        outcomes: vec![
            outcome(r"c:\a\TOP\sub\kept.txt", ItemStatus::Skipped),
            outcome(r"C:\A\both\x.txt", denied),
            outcome(r"C:\A\done\x.txt", ItemStatus::Completed),
            outcome(r"C:\A\gone", ItemStatus::Skipped),
        ],
        aborted: false,
        affected_locations: Vec::new(),
        error_message: None,
        completed_pairs: Vec::new(),
        identities: Vec::new(),
        archive_password_needed: None,
        recycle_vetoed: Vec::new(),
        merged_into_existing: false,
        child_problems: Default::default(),
        refusal: None,
    };
    let of_sources = sources
        .iter()
        .map(|s| outcome(&s.to_string_lossy(), denied));
    res.outcomes.extend(of_sources);
    res.child_problems.not_for_retry = vec![sources[7].clone(), sources[10].clone()];
    let (retry, left_out) = elevated_retry_sources(&sources, &res);
    assert_eq!(retry, sources[1..6]);
    assert_eq!(left_out, 7);
}

#[test]
fn only_items_that_were_denied_access_are_retried() {
    let outcome = |source: &str, status| ItemOutcome {
        source: source.to_string(),
        destination: None,
        status,
    };
    let sources: Vec<WidePath> = ["plain", "skipped", "hresult", "done", "shell", "twice"]
        .iter()
        .chain(&["cancelled", "missing", "refused", "unknown", "unreported"])
        .map(|n| WidePath::from_str_lossless(&format!(r"C:\A\{n}")))
        .collect();
    // Not in the order of the sources, and spelled as the shell may spell them.
    let outcomes = [
        outcome(r"C:\A\done", ItemStatus::Completed),
        outcome(r"c:\a\SHELL", ItemStatus::Failed(0x8027_0021u32 as i32)),
        outcome(r"C:\A\refused", ItemStatus::Failed(50)),
        outcome(r"C:\A\missing", ItemStatus::Failed(2)),
        outcome(r"C:\A\hresult", ItemStatus::Failed(0x8007_0005u32 as i32)),
        outcome(r"C:\A\twice", ItemStatus::Failed(5)),
        outcome(r"C:\A\twice", ItemStatus::Skipped),
        outcome(r"C:\A\cancelled", ItemStatus::Cancelled),
        // Every item of an operation that panicked.
        outcome(r"C:\A\unknown", ItemStatus::Unknown),
        outcome(r"C:\A\plain", ItemStatus::Failed(5)),
        outcome(r"C:\A\skipped", ItemStatus::Skipped),
    ];
    let retried: Vec<String> = access_denied_sources(&sources, &outcomes)
        .iter()
        .map(|p| p.display_name())
        .collect();
    assert_eq!(retried, ["plain", "hresult", "shell"]);

    // The first error is shown only when it is about the denied items.
    assert_eq!(
        elevated_retry_detail(1, 0, Some("Zugriff verweigert")),
        "Zugriff verweigert"
    );
    let detail = elevated_retry_detail(1, 2, Some("Source item not found: x"));
    assert!(!detail.contains("not found"));
    assert!(detail.contains("2 other item(s)"));
}

#[test]
fn a_right_click_in_the_tree_keeps_the_file_selection() {
    let t = RefreshTestApp::new("tree-right-click", 5);
    t.select(&["item_0001.txt", "item_0003.txt"]);
    // The tree sends a plain NMHDR. The rest stands for the memory behind it.
    let notification = NMITEMACTIVATE {
        hdr: NMHDR {
            hwndFrom: t.app.state.borrow().treeview.hwnd,
            idFrom: IDC_TREEVIEW,
            code: NM_RCLICK,
        },
        ptAction: POINT { x: 5, y: 5000 },
        ..Default::default()
    };
    unsafe {
        SendMessageW(
            t.app.hwnd(),
            WM_NOTIFY,
            Some(WPARAM(IDC_TREEVIEW)),
            Some(LPARAM(&notification as *const _ as isize)),
        );
    }
    let inner = t.app.state.borrow();
    assert_eq!(
        shown(&inner).selected_keys,
        HashSet::from([key("item_0001.txt"), key("item_0003.txt")])
    );
}

#[test]
fn run_actions_offer_non_elevated_run_only_for_runnable_files() {
    let ids = |name: &str| -> Vec<u32> {
        let mut items = Vec::new();
        append_run_actions(&mut items, &WidePath::from_str_lossless(name));
        items
            .iter()
            .filter_map(|entry| match entry {
                PopupMenuEntry::Item(item) => Some(item.id),
                PopupMenuEntry::Separator | PopupMenuEntry::Submenu(_) => None,
            })
            .collect()
    };
    for name in [r"C:\W\a.bat", r"C:\W\a.CMD", r"C:\W\a.exe"] {
        assert_eq!(ids(name), vec![IDM_CMD_RUN, IDM_CMD_RUN_AS_ADMIN], "{name}");
    }
    assert_eq!(ids(r"C:\W\a.ps1"), vec![IDM_CMD_RUN_AS_ADMIN]);
    assert!(ids(r"C:\W\a.txt").is_empty());
}

#[test]
fn tree_folder_actions_include_terminal_copy_explorer_and_optional_companions() {
    let mut without_companions = Vec::new();
    append_tree_folder_actions(&mut without_companions, false, None, false, None);
    let ids_without: Vec<u32> = without_companions
        .iter()
        .filter_map(|entry| match entry {
            PopupMenuEntry::Item(item) => Some(item.id),
            PopupMenuEntry::Separator | PopupMenuEntry::Submenu(_) => None,
        })
        .collect();
    assert_eq!(
        ids_without,
        vec![
            IDM_TREE_OPEN_TERMINAL,
            IDM_TREE_COPY_PATH,
            IDM_TREE_SHOW_EXPLORER,
            IDM_TREE_PROPS,
        ]
    );

    let mut with_companions = Vec::new();
    append_tree_folder_actions(&mut with_companions, true, None, true, None);
    let ids_with: Vec<u32> = with_companions
        .iter()
        .filter_map(|entry| match entry {
            PopupMenuEntry::Item(item) => Some(item.id),
            PopupMenuEntry::Separator | PopupMenuEntry::Submenu(_) => None,
        })
        .collect();
    assert_eq!(
        ids_with,
        vec![
            IDM_TREE_LIGHTFRAME,
            IDM_TREE_EVERYTHING,
            IDM_TREE_OPEN_TERMINAL,
            IDM_TREE_COPY_PATH,
            IDM_TREE_SHOW_EXPLORER,
            IDM_TREE_PROPS,
        ]
    );
}

#[test]
fn compute_inline_rename_rect_centers_vertically_and_clamps_to_bounds() {
    let dpi_96 = DpiMetrics::from_dpi(96, false, false);
    let list_rect = RECT {
        left: 217,
        top: 131,
        right: 1000,
        bottom: 500,
    };
    let cell_rc = RECT {
        left: 22,
        top: 280,
        right: 320,
        bottom: 312, // 32px row
    };
    let rc = compute_inline_rename_rect(
        list_rect,
        cell_rc,
        19,
        1,
        26,
        FolderViewMode::Detailed,
        &dpi_96,
    );
    // edit_h = 19 + 2 + 2 = 23; centered in 32px row -> offset (32-23)/2 = 4px
    assert_eq!(rc.bottom - rc.top, 23);
    assert_eq!(rc.top, 131 + 280 + 4);
    assert_eq!(rc.left, 217 + 22);
    assert_eq!(rc.right - rc.left, 298);

    // Compact 24px row clamps edit_h to cell_h = 24
    let compact_rc = compute_inline_rename_rect(
        list_rect,
        RECT {
            left: 22,
            top: 100,
            right: 200,
            bottom: 124,
        },
        19,
        1,
        26,
        FolderViewMode::Detailed,
        &dpi_96,
    );
    assert_eq!(compact_rc.bottom - compact_rc.top, 23);
    assert_eq!(compact_rc.top, 131 + 100);

    // Touch 44px row centers nicely
    let touch_rc = compute_inline_rename_rect(
        list_rect,
        RECT {
            left: 22,
            top: 100,
            right: 200,
            bottom: 144,
        },
        19,
        1,
        26,
        FolderViewMode::Detailed,
        &dpi_96,
    );
    assert_eq!(touch_rc.bottom - touch_rc.top, 23);
    assert_eq!(touch_rc.top, 131 + 100 + 10);

    // Header clamping in Details mode (row scrolled partially under header)
    let clamped_top = compute_inline_rename_rect(
        list_rect,
        RECT {
            left: 22,
            top: 10,
            right: 200,
            bottom: 42,
        },
        19,
        1,
        26,
        FolderViewMode::Detailed,
        &dpi_96,
    );
    assert_eq!(clamped_top.top, 131 + 26);

    // Thumbnails mode aligns top directly to label top (not vertically centered)
    let thumb_rc = compute_inline_rename_rect(
        list_rect,
        RECT {
            left: 40,
            top: 150,
            right: 160,
            bottom: 190,
        },
        19,
        1,
        26,
        FolderViewMode::Thumbnails,
        &dpi_96,
    );
    assert_eq!(thumb_rc.top, 131 + 150);
}

#[test]
fn click_rename_state_machine_gates_and_cancels_correctly() {
    let k1 = EntryKey::from_slice(&"msys64".encode_utf16().collect::<Vec<u16>>());
    // Sole selected label click with list focus -> arms
    assert_eq!(
        evaluate_click_rename_arm(
            Some((9, k1.clone(), true)),
            1,
            true,
            true,
            true,
            true,
            false,
            false,
            false,
        ),
        Some((9, k1.clone()))
    );
    // Unselected item -> does not arm
    assert_eq!(
        evaluate_click_rename_arm(
            Some((9, k1.clone(), true)),
            1,
            false,
            true,
            true,
            true,
            false,
            false,
            false,
        ),
        None
    );
    // Multi-selected -> does not arm
    assert_eq!(
        evaluate_click_rename_arm(
            Some((9, k1.clone(), true)),
            2,
            true,
            true,
            true,
            true,
            false,
            false,
            false,
        ),
        None
    );
    // Modifier held -> does not arm
    assert_eq!(
        evaluate_click_rename_arm(
            Some((9, k1.clone(), true)),
            1,
            true,
            true,
            true,
            true,
            false,
            false,
            true,
        ),
        None
    );
    // Click outside label -> does not arm
    assert_eq!(
        evaluate_click_rename_arm(
            Some((9, k1.clone(), false)),
            1,
            true,
            true,
            true,
            true,
            false,
            false,
            false,
        ),
        None
    );

    let pending = PendingClickRename {
        row: 9,
        key: k1,
        down_pt: POINT { x: 40, y: 315 },
        armed: false,
    };
    assert!(should_arm_click_rename_on_nm_click(
        &pending,
        9,
        POINT { x: 42, y: 316 },
        4,
        4,
        true,
        1,
        true,
    ));
    // Drag distance exceeded -> reject
    assert!(!should_arm_click_rename_on_nm_click(
        &pending,
        9,
        POINT { x: 60, y: 315 },
        4,
        4,
        true,
        1,
        true,
    ));
    // Wrong item -> reject
    assert!(!should_arm_click_rename_on_nm_click(
        &pending,
        8,
        POINT { x: 40, y: 315 },
        4,
        4,
        true,
        1,
        true,
    ));
}

#[test]
fn live_inline_edit_metrics_and_subitem_hittest_alignment() {
    use std::sync::Once;
    use windows::Win32::UI::Controls::{
        ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_FMT, LVCF_SUBITEM,
        LVCF_TEXT, LVCF_WIDTH, LVCFMT_LEFT, LVCOLUMNW, LVM_INSERTCOLUMNW,
        LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMCOUNT, LVN_GETDISPINFOW, LVS_EX_FULLROWSELECT,
        LVS_OWNERDATA, LVS_REPORT, NMLVDISPINFOW, WC_LISTVIEWW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, MoveWindow, WS_POPUP};

    unsafe extern "system" fn test_host_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_NOTIFY {
            let nm = unsafe { &*(lparam.0 as *const NMHDR) };
            if nm.code == LVN_GETDISPINFOW {
                let disp = unsafe { &mut *(lparam.0 as *mut NMLVDISPINFOW) };
                if disp.item.iSubItem == 0 && !disp.item.pszText.is_null() {
                    let txt: Vec<u16> = "msys64\0".encode_utf16().collect();
                    let max_c = disp.item.cchTextMax.max(0) as usize;
                    let n = txt.len().min(max_c);
                    if n > 0 {
                        unsafe {
                            std::ptr::copy_nonoverlapping(txt.as_ptr(), disp.item.pszText.0, n);
                        }
                    }
                }
                return LRESULT(0);
            }
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    static INIT: Once = Once::new();
    let cls: Vec<u16> = "LcInlineAlignTestHost\0".encode_utf16().collect();
    let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).unwrap().into() };
    INIT.call_once(|| {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES,
        };
        unsafe {
            let _ = InitCommonControlsEx(&icc);
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(test_host_proc),
                hInstance: hinst,
                lpszClassName: PCWSTR(cls.as_ptr()),
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }
    });

    let parent = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            500,
            300,
            None,
            None,
            Some(hinst),
            None,
        )
        .expect("host")
    };

    let lv_cls: Vec<u16> = unsafe { WC_LISTVIEWW.as_wide() }
        .iter()
        .copied()
        .chain(Some(0))
        .collect();
    let lv = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(lv_cls.as_ptr()),
            PCWSTR::null(),
            WS_CHILD
                | WS_VISIBLE
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(LVS_REPORT | LVS_OWNERDATA),
            0,
            0,
            500,
            300,
            Some(parent),
            None,
            Some(hinst),
            None,
        )
        .expect("lv")
    };
    unsafe {
        let ex = LVS_EX_FULLROWSELECT;
        SendMessageW(
            lv,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            Some(WPARAM(ex as usize)),
            Some(LPARAM(ex as isize)),
        );
        let mut col_t: Vec<u16> = "Name\0".encode_utf16().collect();
        let col = LVCOLUMNW {
            mask: LVCF_FMT | LVCF_WIDTH | LVCF_TEXT | LVCF_SUBITEM,
            fmt: LVCFMT_LEFT,
            cx: 260,
            pszText: PWSTR(col_t.as_mut_ptr()),
            iSubItem: 0,
            ..Default::default()
        };
        SendMessageW(
            lv,
            LVM_INSERTCOLUMNW,
            Some(WPARAM(0)),
            Some(LPARAM(&col as *const _ as isize)),
        );
        SendMessageW(lv, LVM_SETITEMCOUNT, Some(WPARAM(1)), Some(LPARAM(0)));
    }

    let theme = ThemeResources::new(Palette::light(), 96);
    let edit = create_inline_edit(parent, hinst, 9001);
    configure_inline_edit_metrics(edit, theme.font_body);

    let mut cell_rc = RECT {
        top: 0,
        left: LVIR_LABEL as i32,
        ..Default::default()
    };
    let got_rc = unsafe {
        SendMessageW(
            lv,
            LVM_GETSUBITEMRECT,
            Some(WPARAM(0)),
            Some(LPARAM(&mut cell_rc as *mut _ as isize)),
        )
        .0 != 0
    };
    assert!(got_rc);

    let dpi = DpiMetrics::from_dpi(96, false, false);
    let text_h = measure_font_height(edit, theme.font_body);
    let border_y = unsafe { GetSystemMetrics(SM_CYBORDER) }.max(1);
    let target_rc = compute_inline_rename_rect(
        RECT {
            left: 0,
            top: 0,
            right: 500,
            bottom: 300,
        },
        cell_rc,
        text_h,
        border_y,
        24,
        FolderViewMode::Detailed,
        &dpi,
    );
    let txt_w: Vec<u16> = "msys64\0".encode_utf16().collect();
    unsafe {
        let _ = SetWindowTextW(edit, PCWSTR(txt_w.as_ptr()));
        let _ = MoveWindow(
            edit,
            target_rc.left,
            target_rc.top,
            target_rc.right - target_rc.left,
            target_rc.bottom - target_rc.top,
            false,
        );
    }
    let char0 = unsafe { SendMessageW(edit, EM_POSFROMCHAR_MSG, Some(WPARAM(0)), None).0 };
    let char0_x = (char0 & 0xFFFF) as i16 as i32;
    assert_eq!(
        char0_x, 2,
        "char 0 should sit at 2px inside client rect (3px from border)"
    );

    // Verify LVM_SUBITEMHITTEST on text label sets LVHT_ONITEMLABEL
    let mut ht = LVHITTESTINFO {
        pt: POINT {
            x: cell_rc.left + 8,
            y: (cell_rc.top + cell_rc.bottom) / 2,
        },
        ..Default::default()
    };
    let hit_row = unsafe {
        SendMessageW(
            lv,
            LVM_SUBITEMHITTEST,
            None,
            Some(LPARAM(&mut ht as *mut _ as isize)),
        )
        .0
    };
    assert_eq!(hit_row, 0);
    assert_eq!(ht.iSubItem, 0);
    assert_ne!((ht.flags & LVHT_ONITEMLABEL).0, 0);

    unsafe {
        let _ = DestroyWindow(parent);
    }
}

#[test]
fn deferred_shell_open_action_releases_refcell_borrow_before_execution() {
    let target = WidePath::from_str_lossless(r"C:\Videos\shot-1.mp4");
    let cell = RefCell::new(Some(DeferredUiAction::OpenFileViaShell(target.clone())));
    let taken = cell.borrow_mut().take();
    assert!(cell.try_borrow_mut().is_ok());
    match taken {
        Some(DeferredUiAction::OpenFileViaShell(p)) => assert_eq!(p, target),
        _ => panic!("expected OpenFileViaShell"),
    }
}

#[test]
fn new_tab_opens_at_this_pc_root() {
    assert_eq!(new_tab_default_location(), Location::ThisPc);
}

#[test]
fn live_listview_right_click_selection_sync_replaces_stale_selection() {
    use crate::model::entry::{DirSnapshot, EntryRecord, FILE_ATTR_DIRECTORY, RawBatch};
    use crate::model::sort::{SortColumn, SortDirection, SortSpec};
    use crate::model::tab::CommittedView;
    use crate::ui::listview::build_selection_only_plan;
    use windows::Win32::UI::Controls::{
        LVIF_STATE, LVM_GETITEMRECT, LVM_SETITEMCOUNT, LVS_OWNERDATA, LVS_REPORT,
        LVS_SHOWSELALWAYS, WC_LISTVIEWW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, MoveWindow, WS_CHILD, WS_POPUP, WS_VISIBLE,
    };

    let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
    let host_cls: Vec<u16> = "STATIC\0".encode_utf16().collect();
    let parent = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(host_cls.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            -2000,
            -2000,
            600,
            400,
            None,
            None,
            Some(hinst),
            None,
        )
        .expect("host")
    };
    let lv_cls: Vec<u16> = unsafe { WC_LISTVIEWW.as_wide() }
        .iter()
        .copied()
        .chain(Some(0))
        .collect();
    let lv = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(lv_cls.as_ptr()),
            PCWSTR::null(),
            WS_CHILD
                | WS_VISIBLE
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                    LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS,
                ),
            0,
            0,
            600,
            400,
            Some(parent),
            None,
            Some(hinst),
            None,
        )
        .expect("lv")
    };
    unsafe {
        let ex = windows::Win32::UI::Controls::LVS_EX_FULLROWSELECT;
        SendMessageW(
            lv,
            windows::Win32::UI::Controls::LVM_SETEXTENDEDLISTVIEWSTYLE,
            Some(WPARAM(ex as usize)),
            Some(LPARAM(ex as isize)),
        );
        for (idx, (title, cx)) in [("Name\0", 220i32), ("Date modified\0", 180i32)]
            .into_iter()
            .enumerate()
        {
            let mut col_t: Vec<u16> = title.encode_utf16().collect();
            let col = windows::Win32::UI::Controls::LVCOLUMNW {
                mask: windows::Win32::UI::Controls::LVCF_FMT
                    | windows::Win32::UI::Controls::LVCF_WIDTH
                    | windows::Win32::UI::Controls::LVCF_TEXT
                    | windows::Win32::UI::Controls::LVCF_SUBITEM,
                fmt: windows::Win32::UI::Controls::LVCFMT_LEFT,
                cx,
                pszText: PWSTR(col_t.as_mut_ptr()),
                iSubItem: idx as i32,
                ..Default::default()
            };
            SendMessageW(
                lv,
                windows::Win32::UI::Controls::LVM_INSERTCOLUMNW,
                Some(WPARAM(idx)),
                Some(LPARAM(&col as *const _ as isize)),
            );
        }
        let _ = MoveWindow(lv, 0, 0, 600, 400, false);
        SendMessageW(lv, LVM_SETITEMCOUNT, Some(WPARAM(2)), Some(LPARAM(0)));
    }

    let mut arena = Vec::new();
    let mut entries = Vec::new();
    for name in ["B550", "Telegram Desktop"] {
        let u16s: Vec<u16> = name.encode_utf16().collect();
        let off = arena.len() as u32;
        arena.extend_from_slice(&u16s);
        entries.push(EntryRecord {
            name_offset: off,
            name_len: u16s.len() as u16,
            ext_offset: 0,
            attrs: FILE_ATTR_DIRECTORY,
            reparse_tag: 0,
            size: 0,
            modified_ft: 0,
        });
    }
    let mut snap = DirSnapshot::new(Arc::new(WidePath::from_str_lossless(r"I:\Downloads")));
    snap.append_batch(
        &RawBatch {
            name_arena: arena,
            entries,
            created_ft: Vec::new(),
            accessed_ft: Vec::new(),
            recycle_meta: None,
        },
        crate::model::entry::StorageLimits::default(),
    )
    .unwrap();
    let k0 = snap.entry_key(0);
    let k1 = snap.entry_key(1);
    let mut selected = HashSet::new();
    selected.insert(k0.clone());
    let mut view = CommittedView {
        location: Location::FsPath(WidePath::from_str_lossless(r"I:\Downloads")),
        snapshot: Arc::new(snap),
        ordered_indices: vec![0, 1],
        base_sorted: None,
        stats: Default::default(),
        sort: SortSpec {
            column: SortColumn::Name,
            direction: SortDirection::Ascending,
        },
        filter_text: String::new(),
        show_hidden: false,
        selected_keys: selected,
        focused_key: Some(k0.clone()),
        top_anchor_key: None,
        keep_focused_visible: true,
        is_streaming: false,
        is_dirty: false,
    };

    // Initially select row 0 ("B550")
    let plan0 = build_selection_only_plan(&view);
    crate::ui::listview::apply_selection_sync_plan(lv, &plan0);

    // Hit-test row 1 ("Telegram Desktop") across subitem/whitespace x=320
    let mut rc1 = RECT::default();
    unsafe {
        SendMessageW(
            lv,
            LVM_GETITEMRECT,
            Some(WPARAM(1)),
            Some(LPARAM(&mut rc1 as *mut _ as isize)),
        );
    }
    let mut ht = LVHITTESTINFO {
        pt: POINT {
            x: 320,
            y: (rc1.top + rc1.bottom) / 2,
        },
        ..Default::default()
    };
    let hit = unsafe {
        SendMessageW(
            lv,
            LVM_SUBITEMHITTEST,
            None,
            Some(LPARAM(&mut ht as *mut _ as isize)),
        )
        .0
    };
    assert_eq!(hit, 1);

    // Sync selection exclusively to hit row 1
    let ei = view.entry_index_at_row(hit as usize).unwrap();
    let hit_key = view.snapshot.entry_key(ei);
    view.selected_keys.clear();
    view.selected_keys.insert(hit_key.clone());
    view.focused_key = Some(hit_key.clone());
    let plan1 = build_selection_only_plan(&view);
    crate::ui::listview::apply_selection_sync_plan(lv, &plan1);

    let _ = LVIF_STATE;
    let st0 = unsafe {
        SendMessageW(
            lv,
            LVM_GETITEMSTATE,
            Some(WPARAM(0)),
            Some(LPARAM((LVIS_SELECTED.0 | LVIS_FOCUSED.0) as isize)),
        )
        .0 as u32
    };
    let st1 = unsafe {
        SendMessageW(
            lv,
            LVM_GETITEMSTATE,
            Some(WPARAM(1)),
            Some(LPARAM((LVIS_SELECTED.0 | LVIS_FOCUSED.0) as isize)),
        )
        .0 as u32
    };
    assert_eq!(st0, 0, "old selection B550 must be cleared");
    assert_eq!(
        st1 & (LVIS_SELECTED.0 | LVIS_FOCUSED.0),
        LVIS_SELECTED.0 | LVIS_FOCUSED.0,
        "right-clicked Telegram Desktop must be selected and focused"
    );
    assert_eq!(view.selected_keys.len(), 1);
    assert!(view.selected_keys.contains(&k1));
    assert!(!view.selected_keys.contains(&k0));

    unsafe {
        let _ = DestroyWindow(parent);
    }
}

#[test]
fn operation_summary_omits_zeros_groups_folder_and_avoids_orphan_bullets() {
    let res = crate::shell::ops_sta::WriteResult {
        operation_id: 42,
        verb: WriteVerb::PermanentDelete,
        outcomes: vec![
            crate::shell::ops_sta::ItemOutcome {
                source: r"C:\Users\CDAND\Pictures\Screenshots\april.carter.official_2025.jpg"
                    .to_string(),
                destination: None,
                status: ItemStatus::Skipped,
            },
            crate::shell::ops_sta::ItemOutcome {
                source: r"C:\Users\CDAND\Pictures\Screenshots\artistic_diffusion_2024.jpg"
                    .to_string(),
                destination: None,
                status: ItemStatus::Cancelled,
            },
            crate::shell::ops_sta::ItemOutcome {
                source: r"C:\Users\CDAND\Pictures\Screenshots\another_cancelled.jpg".to_string(),
                destination: None,
                status: ItemStatus::Cancelled,
            },
        ],
        aborted: true,
        affected_locations: Vec::new(),
        error_message: Some("Operation cancelled.".to_string()),
        completed_pairs: Vec::new(),
        archive_password_needed: None,
        recycle_vetoed: Vec::new(),
        merged_into_existing: false,
        child_problems: Default::default(),
        identities: Vec::new(),
        refusal: None,
    };

    let (title, heading, body, details, icon, copy_text) = format_operation_summary(&res);
    assert_eq!(title, "Delete Summary");
    assert_eq!(heading, "Delete cancelled");
    assert_eq!(icon, MessageIcon::Warning);
    assert!(body.contains("1 skipped"));
    assert!(body.contains("2 cancelled"));
    assert!(!body.contains("Completed:"));
    assert!(!body.contains("Failed:"));
    assert!(!body.contains("Unknown:"));
    assert!(!body.contains("Operation cancelled."));
    assert!(body.contains(r"Folder: C:\Users\CDAND\Pictures\Screenshots"));

    let det = details.expect("expected affected item details");
    assert!(!det.contains("•\n"));
    assert!(det.contains("april.carter.official_2025.jpg — Skipped"));
    assert!(det.contains("artistic_diffusion_2024.jpg — Cancelled"));

    let copy = copy_text.expect("expected copy text");
    assert!(
        copy.contains(
            r"C:\Users\CDAND\Pictures\Screenshots\april.carter.official_2025.jpg — Skipped"
        )
    );
}

#[test]
fn operation_summary_lists_problems_inside_folders() {
    let mut child_problems = crate::shell::ops_sta::ChildProblems::default();
    let child = WidePath::from_os_str(r"C:\A\dir\sub\bad.txt".as_ref());
    child_problems.add(&child, ItemStatus::Failed(32), None);
    let res = crate::shell::ops_sta::WriteResult {
        operation_id: 1,
        verb: WriteVerb::Copy,
        outcomes: vec![crate::shell::ops_sta::ItemOutcome {
            source: r"C:\A\dir".to_string(),
            destination: None,
            status: ItemStatus::Failed(32),
        }],
        aborted: false,
        affected_locations: Vec::new(),
        error_message: None,
        completed_pairs: Vec::new(),
        archive_password_needed: None,
        recycle_vetoed: Vec::new(),
        merged_into_existing: false,
        child_problems,
        identities: Vec::new(),
        refusal: None,
    };
    let (_, _, _, details, _, copy_text) = format_operation_summary(&res);
    for text in [details.unwrap(), copy_text.unwrap()] {
        assert!(text.contains("Inside folders: 1 failed"), "{text}");
        assert!(
            text.contains(r"C:\A\dir\sub\bad.txt — Failed (error 32)"),
            "{text}"
        );
    }
}

#[test]
fn drag_tab_hover_transition_starts_keeps_and_cancels_correctly() {
    // Inactive tab starts countdown
    assert_eq!(
        resolve_drag_tab_hover_transition(None, Some((1, 200)), 0),
        DragTabHoverAction::Start(200)
    );
    // Repeating DragOver inside the same inactive tab does not reset countdown
    assert_eq!(
        resolve_drag_tab_hover_transition(Some(200), Some((1, 200)), 0),
        DragTabHoverAction::Keep
    );
    // Moving to a different inactive tab restarts countdown for that tab
    assert_eq!(
        resolve_drag_tab_hover_transition(Some(200), Some((2, 300)), 0),
        DragTabHoverAction::Start(300)
    );
    // Moving onto active tab cancels pending countdown
    assert_eq!(
        resolve_drag_tab_hover_transition(Some(200), Some((0, 100)), 0),
        DragTabHoverAction::Cancel
    );
    // Leaving tabs / DragLeave cancels pending countdown, or keeps idle when none
    assert_eq!(
        resolve_drag_tab_hover_transition(Some(200), None, 0),
        DragTabHoverAction::Cancel
    );
    assert_eq!(
        resolve_drag_tab_hover_transition(None, None, 0),
        DragTabHoverAction::Keep
    );
}

#[test]
fn recycle_veto_question_defaults_to_no_and_lists_items() {
    let veto = RecycleVetoPrompt {
        body: "body".to_string(),
        details: Some("a\nb".to_string()),
        identities: Vec::new(),
    };
    let mut opts = build_delete_confirm_options("Confirm Permanent Delete", &veto.body);
    apply_recycle_veto(&mut opts, &veto);
    assert_eq!(opts.default_button, MessageResult::No);
    assert_eq!(opts.details, Some("a\nb"));
}

#[test]
fn approved_permanent_delete_is_not_reported_as_failed() {
    let mut res = crate::shell::ops_sta::WriteResult {
        operation_id: 1,
        verb: WriteVerb::Recycle,
        outcomes: vec![crate::shell::ops_sta::ItemOutcome {
            source: r"C:\A\big.iso".to_string(),
            destination: None,
            status: ItemStatus::Unknown,
        }],
        aborted: false,
        affected_locations: Vec::new(),
        error_message: None,
        completed_pairs: Vec::new(),
        archive_password_needed: None,
        recycle_vetoed: Vec::new(),
        merged_into_existing: false,
        child_problems: Default::default(),
        identities: Vec::new(),
        refusal: None,
    };
    let (_, heading, body, details, icon, _) = format_operation_summary(&res);
    assert_eq!(heading, "Deleted without a Recycle Bin copy");
    assert_eq!(icon, MessageIcon::Warning);
    assert!(body.contains("1 not in the Recycle Bin"));
    assert!(details.unwrap().ends_with("Not in the Recycle Bin"));

    // With an error the same status means the item was never processed.
    res.error_message = Some("Item not found".to_string());
    assert_eq!(format_operation_summary(&res).1, "Delete failed");
}

#[test]
fn delete_confirm_options_default_to_yes() {
    let opts = build_delete_confirm_options(
        "Confirm Permanent Delete",
        "Permanently delete 2 selected items?",
    );
    assert_eq!(opts.title, "Confirm Permanent Delete");
    assert_eq!(opts.body, "Permanently delete 2 selected items?");
    assert_eq!(opts.icon, MessageIcon::Warning);
    assert_eq!(opts.buttons, MessageButtons::YesNo);
    assert_eq!(opts.default_button, MessageResult::Yes);
    assert!(opts.heading.is_none());
    assert!(opts.details.is_none());
    assert!(opts.copy_text.is_none());
}

#[test]
fn focus_restore_resolution_remembers_child_and_falls_back_to_active_list() {
    let hwnd_main = HWND(100 as *mut _);
    let hwnd_list = HWND(200 as *mut _);
    let hwnd_tree = HWND(300 as *mut _);
    let hwnd_hidden = HWND(400 as *mut _);
    let hwnd_other = HWND(500 as *mut _);

    assert_eq!(
        should_remember_focused_child(HWND::default(), hwnd_main, false),
        None
    );
    assert_eq!(
        should_remember_focused_child(hwnd_main, hwnd_main, false),
        None
    );
    assert_eq!(
        should_remember_focused_child(hwnd_other, hwnd_main, false),
        None
    );
    assert_eq!(
        should_remember_focused_child(hwnd_tree, hwnd_main, true),
        Some(hwnd_tree)
    );

    let restorable = |h: HWND| h == hwnd_list || h == hwnd_tree;
    assert_eq!(
        resolve_restore_focus_target(Some(hwnd_tree), Some(0), hwnd_main, hwnd_list, restorable),
        hwnd_main
    );
    assert_eq!(
        resolve_restore_focus_target(Some(hwnd_tree), None, hwnd_main, hwnd_list, restorable),
        hwnd_tree
    );
    assert_eq!(
        resolve_restore_focus_target(None, None, hwnd_main, hwnd_list, restorable),
        hwnd_list
    );
    assert_eq!(
        resolve_restore_focus_target(Some(hwnd_main), None, hwnd_main, hwnd_list, restorable),
        hwnd_list
    );
    assert_eq!(
        resolve_restore_focus_target(Some(hwnd_hidden), None, hwnd_main, hwnd_list, restorable),
        hwnd_list
    );
}

#[test]
fn focus_restore_win32_predicate_skips_hidden_child_and_falls_back_to_visible_list() {
    use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, SW_SHOWNOACTIVATE, ShowWindow, WS_CHILD, WS_POPUP,
        WS_VISIBLE,
    };

    let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
    let cls: Vec<u16> = "STATIC\0".encode_utf16().collect();
    let parent = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            -2000,
            -2000,
            200,
            200,
            None,
            None,
            Some(hinst),
            None,
        )
        .expect("parent")
    };
    let child_visible = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls.as_ptr()),
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE,
            0,
            0,
            50,
            50,
            Some(parent),
            None,
            Some(hinst),
            None,
        )
        .expect("child_visible")
    };
    let child_saved = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls.as_ptr()),
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE,
            60,
            0,
            50,
            50,
            Some(parent),
            None,
            Some(hinst),
            None,
        )
        .expect("child_saved")
    };
    let child_hidden = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls.as_ptr()),
            PCWSTR::null(),
            WS_CHILD,
            120,
            0,
            50,
            50,
            Some(parent),
            None,
            Some(hinst),
            None,
        )
        .expect("child_hidden")
    };

    // Note: IsWindowVisible requires parent to be visible too.
    unsafe {
        let _ = ShowWindow(parent, SW_SHOWNOACTIVATE);
    }

    let pred = |h: HWND| is_restorable_child_hwnd(parent, h);
    assert!(pred(child_visible));
    assert!(pred(child_saved));
    assert!(!pred(child_hidden));

    assert_eq!(
        resolve_restore_focus_target(Some(child_saved), None, parent, child_visible, pred),
        child_saved
    );
    assert_eq!(
        resolve_restore_focus_target(Some(child_hidden), None, parent, child_visible, pred),
        child_visible
    );

    unsafe {
        let _ = EnableWindow(child_saved, false);
    }
    assert!(!pred(child_saved));
    assert_eq!(
        resolve_restore_focus_target(Some(child_saved), None, parent, child_visible, pred),
        child_visible
    );

    unsafe {
        let _ = DestroyWindow(parent);
    }
}

#[test]
fn permanent_delete_key_handles_shift_and_numpad_del_under_numlock() {
    let make_lp = |scan: u8, extended: bool| {
        LPARAM(((scan as isize) << 16) | if extended { 1 << 24 } else { 0 })
    };

    let dedicated_del = make_lp(0x53, true);
    assert!(!is_permanent_delete_key(
        VK_DELETE.0,
        dedicated_del,
        false,
        false
    ));
    assert!(!is_permanent_delete_key(
        VK_DELETE.0,
        dedicated_del,
        false,
        true
    ));
    assert!(is_permanent_delete_key(
        VK_DELETE.0,
        dedicated_del,
        true,
        false
    ));
    assert!(is_permanent_delete_key(
        VK_DELETE.0,
        dedicated_del,
        true,
        true
    ));

    let numpad_del = make_lp(0x53, false);
    assert!(!is_permanent_delete_key(
        VK_DELETE.0,
        numpad_del,
        false,
        false
    ));
    assert!(is_permanent_delete_key(
        VK_DELETE.0,
        numpad_del,
        true,
        false
    ));
    assert!(is_permanent_delete_key(VK_DELETE.0, numpad_del, true, true));
    // Windows sends a synthetic Shift-up before non-extended Numpad Del when NumLock is ON.
    assert!(is_permanent_delete_key(
        VK_DELETE.0,
        numpad_del,
        false,
        true
    ));

    assert!(!is_permanent_delete_key(
        VK_DELETE.0,
        LPARAM(0),
        false,
        true
    ));
    assert!(is_permanent_delete_key(VK_DELETE.0, LPARAM(0), true, true));
    assert!(!is_permanent_delete_key(
        VK_RETURN.0,
        numpad_del,
        true,
        true
    ));
}

#[test]
fn empty_folder_paste_routes_only_on_empty_surface_outside_edit_controls() {
    assert!(should_route_empty_folder_paste(true, false, false, false));
    assert!(!should_route_empty_folder_paste(true, true, false, false));
    assert!(!should_route_empty_folder_paste(false, false, false, false));
    assert!(!should_route_empty_folder_paste(true, false, true, false));
    assert!(!should_route_empty_folder_paste(true, false, false, true));
}

#[test]
fn bench_and_test_sessions_never_use_the_real_settings_file() {
    let normal = LaunchOptions {
        initial_location: None,
        select_entry: None,
        limits: StorageLimits::default(),
        fake_mode: None,
        bench_actions: Vec::new(),
        bench_exit_after_settled_ms: None,
        metrics: None,
        settings_override: None,
        theme_override: None,
        size_override: None,
        relaunch_tabs: RelaunchTabs::default(),
        shell_integrations: true,
    };
    assert!(!normal.is_bench_or_test_session());
    assert!(normal.may_use_settings_file());

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "lc-session-settings-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir(&dir).unwrap();
    let metrics = Arc::new(MetricsSink::open(dir.join("m.jsonl"), 0).unwrap());

    let mut sessions: Vec<(&str, LaunchOptions)> = Vec::new();
    let mut add = |name, change: &dyn Fn(&mut LaunchOptions)| {
        let mut opts = normal.clone();
        change(&mut opts);
        sessions.push((name, opts));
    };
    add("bench action", &|o| o.bench_actions.push("quit".into()));
    add("bench exit", &|o| o.bench_exit_after_settled_ms = Some(0));
    add("metrics", &|o| o.metrics = Some(Arc::clone(&metrics)));
    add("fake dir", &|o| o.fake_mode = FakeMode::parse("slow:1"));
    add("theme", &|o| o.theme_override = Some(ThemeKind::Dark));
    add("size", &|o| o.size_override = Some((800, 600)));
    add("entry cap", &|o| o.limits.max_entries = 1);
    add("memory cap", &|o| o.limits.max_bytes = 1);

    for (name, mut opts) in sessions {
        assert!(opts.is_bench_or_test_session(), "{name}");
        assert!(!opts.may_use_settings_file(), "{name}");
        let (_, path, notice) = opts.load_session_settings();
        assert_eq!((path, notice), (None, None), "{name}");

        let given = dir.join("settings.json");
        opts.settings_override = Some(given.clone());
        let (_, path, _) = opts.load_session_settings();
        assert_eq!(path, Some(given), "{name}");
    }
    drop(metrics);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn recent_op_history_enforces_entry_detail_and_reveal_bounds() {
    let mut hist = RecentOpHistory::default();
    let big_detail = "é".repeat(MAX_RECENT_OP_DETAIL_CHARS + 500);
    let many_keys: Vec<EntryKey> = (0..(MAX_RECENT_OP_REVEAL_KEYS + 30))
        .map(|i| EntryKey::from_slice(&format!("f{i}.txt").encode_utf16().collect::<Vec<_>>()))
        .collect();

    for i in 0..(MAX_RECENT_OP_HISTORY + 5) {
        hist.push(
            format!("Op {i}"),
            big_detail.clone(),
            Some((WidePath::from_str_lossless(r"C:\Dest"), many_keys.clone())),
            i % 2 == 0,
        );
    }

    assert_eq!(hist.entries().len(), MAX_RECENT_OP_HISTORY);
    let newest = hist.get(0).unwrap();
    assert_eq!(newest.summary, format!("Op {}", MAX_RECENT_OP_HISTORY + 4));
    assert!(newest.detail.ends_with('…'));
    assert_eq!(
        newest.detail.chars().count(),
        MAX_RECENT_OP_DETAIL_CHARS + 1
    );
    assert_eq!(
        newest.reveal_target.as_ref().unwrap().1.len(),
        MAX_RECENT_OP_REVEAL_KEYS
    );

    hist.clear();
    assert!(hist.entries().is_empty());
}

#[test]
fn returning_to_the_window_shows_files_that_no_watcher_reported() {
    let t = RefreshTestApp::new("focus-recheck", 10);
    {
        let mut inner = t.app.state.borrow_mut();
        // As after a watcher error.
        inner.watcher = None;
        inner.watched_dir = None;
        std::fs::write(t.work.join("new.txt"), b"x").unwrap();
        inner.eject_busy = true;
        inner.recheck_folder_on_return();
        assert!(inner.refresh.is_none() && inner.watcher.is_none());
        inner.eject_busy = false;
        inner.recheck_folder_on_return();
    }
    t.pump_until("the new file", |inner| {
        shown(inner).ordered_indices.len() == 11
    });
    assert!(t.app.state.borrow().watcher.is_some());
}

#[test]
fn a_copied_folder_is_offered_and_opens_in_a_new_tab() {
    let t = RefreshTestApp::new("clipboard-offer", 1);
    let other = t.root.join("other");
    std::fs::create_dir(&other).unwrap();
    let other = WidePath::from_os_str(other.as_os_str());
    let mut inner = t.app.state.borrow_mut();
    // Off by default.
    inner.handle_clipboard_folder(other.clone(), crate::shell::clipboard::clipboard_number());
    assert!(inner.clipboard_offer.is_none());

    inner.status_action_label = Some("Show files".to_string());
    inner.set_clipboard_offer(Some(other.clone()));
    let label = inner.chrome.status_action_label.clone();
    assert_eq!(label.as_deref(), Some("Open \"other\""));
    inner.run_status_action();
    assert_eq!(inner.tabs.len(), 2);
    assert_eq!(
        inner.active_tab().visible_location().as_fs_path(),
        Some(&other)
    );
    assert_eq!(inner.status_action_text().as_deref(), Some("Show files"));
}
