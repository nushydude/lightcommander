//! The window procedure of the main window and its handlers for list and tree notifications.

use super::*;

const WM_CLIPBOARDUPDATE_MSG: u32 = 0x031D;

const WM_APP_DRAIN_DEFERRED: u32 = WM_APP + 18;

const SHUTDOWN_BLOCK_REASON: PCWSTR = w!("A file operation is still running.");

const WM_MOUSELEAVE_MSG: u32 = 0x02A3;
const WM_APPCOMMAND_MSG: u32 = 0x0319;
const APPCOMMAND_BROWSER_BACKWARD: usize = 1;
const APPCOMMAND_BROWSER_FORWARD: usize = 2;
const EN_KILLFOCUS_CODE: u32 = 0x0200;

pub(super) unsafe extern "system" fn main_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let res = catch_unwind(AssertUnwindSafe(|| unsafe {
        wnd_proc_inner(hwnd, msg, wparam, lparam)
    }));
    res.unwrap_or_else(|_| {
        crate::crash::note_abandoned_message(msg);
        LRESULT(0)
    })
}

pub(super) unsafe fn wnd_proc_inner(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let _ = lparam.0 as *const CREATESTRUCTW;
        return LRESULT(0);
    }

    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowInner>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { Rc::from_raw(ptr) };
    let state_keep = Rc::clone(&state);
    std::mem::forget(state_keep);

    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_SIZE => {
            state.borrow_mut().layout_children();
            flush_win_sync(&state);
            if wparam.0 == SIZE_RESTORED as usize || wparam.0 == SIZE_MAXIMIZED as usize {
                state.borrow_mut().capture_window_placement();
            }
            return LRESULT(0);
        }
        WM_EXITSIZEMOVE => {
            state.borrow_mut().capture_window_placement();
            return LRESULT(0);
        }
        WM_PAINT => {
            if let Ok(inner) = state.try_borrow() {
                inner.paint_chrome();
            } else {
                let mut ps = PAINTSTRUCT::default();
                unsafe {
                    let _ = BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                }
            }
            return LRESULT(0);
        }
        WM_COPYDATA => {
            if lparam.0 == 0 {
                return LRESULT(0);
            }
            let cds = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
            if let Some(path) = decode_unpin_copydata(cds) {
                {
                    let Ok(mut inner) = state.try_borrow_mut() else {
                        return LRESULT(0);
                    };
                    inner.apply_jump_list_removals(&[path]);
                    inner.schedule_jump_list(true);
                }
                flush_win_sync(&state);
                return LRESULT(1);
            }
            let Some((opt_loc, select_key)) = decode_external_open_copydata(cds) else {
                return LRESULT(0);
            };
            {
                let Ok(mut inner) = state.try_borrow_mut() else {
                    return LRESULT(0);
                };
                if inner.in_modal_prompt {
                    return LRESULT(0);
                }
                let loc = resolve_startup_location(opt_loc);
                inner.open_tab_with_reveal(loc, select_key, true);
            }
            flush_win_sync(&state);
            unsafe {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
            }
            return LRESULT(1);
        }
        WM_ACTIVATE => {
            let active = (wparam.0 & 0xFFFF) != 0;
            let mut updated = false;
            if let Ok(mut inner) = state.try_borrow_mut() {
                inner.window_active = active;
                if !active {
                    inner.remember_current_focus_child();
                    inner.cancel_pending_click_rename();
                }
                inner.this_pc_view.set_window_active(active);
                inner.sync_drive_space_refresh_timer();
                inner.pending_sync.repaint_lv = true;
                inner.pending_sync.repaint_main = true;
                if active {
                    inner.schedule_jump_list(false);
                    if matches!(inner.active_tab().visible_location(), Location::ThisPc) {
                        inner.maybe_refresh_drives(false);
                    }
                    // Null if the focus comes from another program, not from one of our dialogs.
                    if lparam.0 == 0 {
                        inner.recheck_folder_on_return();
                        inner.check_clipboard_for_folder();
                    }
                }
                updated = true;
            }
            if updated {
                flush_win_sync(&state);
            }
        }
        WM_SETFOCUS => {
            let target = state
                .try_borrow()
                .ok()
                .and_then(|inner| inner.compute_restore_focus_target());
            if let Some(target_hwnd) = target {
                unsafe {
                    let _ = SetFocus(Some(target_hwnd));
                    let _ = InvalidateRect(Some(target_hwnd), None, false);
                }
                return LRESULT(0);
            }
        }
        WM_KILLFOCUS => {
            let next_focus = HWND(wparam.0 as *mut _);
            if !next_focus.0.is_null()
                && unsafe { IsChild(hwnd, next_focus).as_bool() }
                && let Ok(mut inner) = state.try_borrow_mut()
            {
                inner.focused_chrome_idx = None;
                inner.last_focused_child = Some(next_focus);
            }
        }
        WM_SETCURSOR => {
            let mut pt = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
                let _ = ScreenToClient(hwnd, &mut pt);
            }
            let Ok(inner) = state.try_borrow() else {
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            };
            let sr = inner.splitter_rect;
            drop(inner);
            if pt.x >= sr.left && pt.x < sr.right && pt.y >= sr.top && pt.y < sr.bottom {
                unsafe {
                    if let Ok(cur) = LoadCursorW(None, IDC_SIZEWE) {
                        SetCursor(Some(cur));
                    }
                }
                return LRESULT(1);
            }
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut need_flush = false;
            {
                let mut inner = state.borrow_mut();
                if inner.dragging_splitter {
                    let new_dip = inner.dpi.dip_width(x).clamp(150, 460);
                    if inner.settings.nav_pane_width_dip != new_dip {
                        inner.settings.nav_pane_width_dip = new_dip;
                        inner.dirty_settings.nav_pane_width_dip = true;
                        inner.layout_children();
                        inner.pending_sync.repaint_main = true;
                        need_flush = true;
                    }
                } else if let Some(mut drag) = inner.pin_drag {
                    let mut pt = POINT { x, y };
                    unsafe {
                        let _ = ClientToScreen(hwnd, &mut pt);
                        let _ = ScreenToClient(inner.treeview.hwnd, &mut pt);
                    }
                    if let Some((slot, anchor_hitem, after)) =
                        inner.treeview.pin_reorder_slot_at_client_y(pt.y)
                    {
                        drag.drop_slot = slot;
                        inner.pin_drag = Some(drag);
                        inner.treeview.set_insert_mark(
                            anchor_hitem,
                            after,
                            inner.theme.palette.focus,
                        );
                    }
                } else if let Some(mut drag) = inner.tab_drag {
                    let threshold = inner.dpi.scale(6);
                    if !drag.dragging && (x - drag.start_x).abs() >= threshold {
                        drag.dragging = true;
                    }
                    if drag.dragging
                        && let Some(drop_idx) = inner.chrome.tab_drop_index(x)
                    {
                        drag.drop_idx = drop_idx;
                        let ind_x = inner.chrome.tab_drop_indicator_x(drop_idx);
                        inner.chrome.set_drag_indicator(ind_x);
                        inner.pending_sync.repaint_main = true;
                        need_flush = true;
                    }
                    inner.tab_drag = Some(drag);
                } else {
                    let new_hover = inner.chrome.hit_test(x, y);
                    if new_hover != inner.hover_target {
                        inner.set_hover_target(new_hover);
                        need_flush = true;
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        unsafe {
                            let _ = TrackMouseEvent(&mut tme);
                        }
                    }
                }
            }
            if need_flush {
                flush_win_sync(&state);
            }
            return LRESULT(0);
        }
        WM_MOUSELEAVE_MSG => {
            let mut need_flush = false;
            {
                let mut inner = state.borrow_mut();
                if inner.hover_target.is_some() {
                    inner.set_hover_target(None);
                    need_flush = true;
                }
            }
            if need_flush {
                flush_win_sync(&state);
            }
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut capture = false;
            let mut handled = false;
            {
                let mut inner = state.borrow_mut();
                let sr = inner.splitter_rect;
                if x >= sr.left && x < sr.right && y >= sr.top && y < sr.bottom {
                    inner.dragging_splitter = true;
                    capture = true;
                    handled = true;
                } else if let Some((sep_rc, sep_loc)) =
                    inner.chrome.hit_test_breadcrumb_separator(x, y)
                {
                    handled = true;
                    if inner.address_editing {
                        inner.set_address_editing(false);
                    }
                    inner.prepare_breadcrumb_children_menu(sep_loc, sep_rc);
                } else if let Some(target) = inner.chrome.hit_test(x, y) {
                    handled = true;
                    match target {
                        ChromeTarget::Tab(idx) => {
                            if inner.address_editing {
                                inner.set_address_editing(false);
                            }
                            inner.tab_drag = Some(TabDragState {
                                source_idx: idx,
                                start_x: x,
                                dragging: false,
                                drop_idx: idx,
                            });
                            capture = true;
                        }
                        ChromeTarget::BreadcrumbSegment(_) | ChromeTarget::BreadcrumbEmptySpace => {
                            if inner.address_editing && target != ChromeTarget::BreadcrumbEmptySpace
                            {
                                inner.set_address_editing(false);
                            }
                            inner.activate_chrome_target(&target);
                        }
                        _ => {
                            if inner.address_editing {
                                inner.set_address_editing(false);
                            }
                            let is_enabled = inner
                                .chrome
                                .buttons
                                .iter()
                                .find(|b| b.target == target)
                                .is_none_or(|b| b.enabled);
                            if is_enabled {
                                inner.pressed_target = Some(target);
                                capture = true;
                            }
                            inner.pending_sync.repaint_main = true;
                        }
                    }
                } else if inner.address_editing {
                    inner.set_address_editing(false);
                }
            }
            if capture {
                unsafe {
                    SetCapture(hwnd);
                }
            }
            drain_deferred_ui(&state);
            if handled {
                return LRESULT(0);
            }
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut release = false;
            {
                let mut inner = state.borrow_mut();
                if inner.dragging_splitter {
                    inner.dragging_splitter = false;
                    inner.request_settings_save();
                    release = true;
                } else if let Some(drag) = inner.pin_drag.take() {
                    release = true;
                    inner.treeview.clear_insert_mark();
                    if let Some(insert_idx) = compute_pin_reorder(
                        inner.settings.pins.len(),
                        drag.source_idx,
                        drag.drop_slot,
                    ) {
                        let moved = inner.settings.pins.remove(drag.source_idx);
                        inner.settings.pins.insert(insert_idx, moved);
                        inner.persist_pins();
                    }
                } else if let Some(drag) = inner.tab_drag.take() {
                    release = true;
                    inner.chrome.set_drag_indicator(None);
                    inner.pending_sync.repaint_main = true;
                    if drag.dragging {
                        if let Some((insert_idx, new_active)) = compute_tab_reorder(
                            inner.tabs.len(),
                            inner.active_tab,
                            drag.source_idx,
                            drag.drop_idx,
                        ) {
                            let moved = inner.tabs.remove(drag.source_idx);
                            inner.tabs.insert(insert_idx, moved);
                            inner.active_tab = new_active;
                            inner.refresh_chrome_only();
                        }
                    } else if inner.chrome.hit_test(x, y)
                        == Some(ChromeTarget::Tab(drag.source_idx))
                    {
                        inner.switch_to_tab(drag.source_idx);
                    }
                } else if let Some(pressed) = inner.pressed_target.take() {
                    release = true;
                    inner.pending_sync.repaint_main = true;
                    if inner.chrome.hit_test(x, y).as_ref() == Some(&pressed) {
                        let is_enabled = inner
                            .chrome
                            .buttons
                            .iter()
                            .find(|b| b.target == pressed)
                            .is_none_or(|b| b.enabled);
                        if is_enabled {
                            inner.activate_chrome_target(&pressed);
                        }
                    }
                }
            }
            if release {
                unsafe {
                    let _ = ReleaseCapture();
                }
                drain_deferred_ui(&state);
                return LRESULT(0);
            }
        }
        WM_RBUTTONDOWN => {
            let mut release = false;
            {
                let mut inner = state.borrow_mut();
                if inner.pin_drag.take().is_some() {
                    inner.treeview.clear_insert_mark();
                    release = true;
                }
            }
            if release {
                unsafe {
                    let _ = ReleaseCapture();
                }
                return LRESULT(0);
            }
        }
        WM_CAPTURECHANGED => {
            let mut need_flush = false;
            {
                let mut inner = state.borrow_mut();
                inner.dragging_splitter = false;
                if inner.pin_drag.take().is_some() {
                    inner.treeview.clear_insert_mark();
                }
                if let Some(drag) = inner.tab_drag.take() {
                    if drag.dragging {
                        inner.chrome.set_drag_indicator(None);
                    }
                    inner.pending_sync.repaint_main = true;
                    need_flush = true;
                }
                if inner.pressed_target.take().is_some() {
                    inner.pending_sync.repaint_main = true;
                    need_flush = true;
                }
            }
            if need_flush {
                flush_win_sync(&state);
            }
        }
        WM_MBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut handled = false;
            {
                let mut inner = state.borrow_mut();
                match inner.chrome.hit_test(x, y) {
                    Some(ChromeTarget::Tab(idx)) => {
                        inner.close_tab(idx);
                        handled = true;
                    }
                    Some(ChromeTarget::BreadcrumbSegment(loc)) => {
                        inner.open_tab(loc, false);
                        handled = true;
                    }
                    _ => {}
                }
            }
            if handled {
                drain_deferred_ui(&state);
                return LRESULT(0);
            }
        }
        WM_XBUTTONUP => {
            let xb = ((wparam.0 >> 16) & 0xFFFF) as u16;
            if let Some(cmd) = command_for_xbutton(xb) {
                state.borrow_mut().execute_command(cmd);
                drain_deferred_ui(&state);
                return LRESULT(1);
            }
        }
        WM_APPCOMMAND_MSG => {
            let app_cmd = ((lparam.0 >> 16) & 0x0FFF) as usize;
            let cmd = match app_cmd {
                APPCOMMAND_BROWSER_BACKWARD => Some(Command::Back),
                APPCOMMAND_BROWSER_FORWARD => Some(Command::Forward),
                _ => None,
            };
            if let Some(c) = cmd {
                state.borrow_mut().execute_command(c);
                drain_deferred_ui(&state);
                return LRESULT(1);
            }
        }
        WM_CONTEXTMENU => {
            state.borrow_mut().cancel_pending_click_rename();
            let target_hwnd = HWND(wparam.0 as *mut _);
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let is_keyboard = x == -1 && y == -1;
            let pt = if is_keyboard {
                let mut cp = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut cp);
                }
                cp
            } else {
                POINT { x, y }
            };
            let (
                lv,
                this_pc_hwnd,
                tv,
                hdr_hwnd,
                list_rect,
                overlay_p,
                overlay_s,
                is_details_mode,
                this_pc_vis,
            ) = {
                let inner = state.borrow();
                (
                    inner.listview.hwnd,
                    inner.this_pc_view.hwnd,
                    inner.treeview.hwnd,
                    inner.listview.header_hwnd(),
                    inner.list_rect,
                    inner.btn_overlay_primary,
                    inner.btn_overlay_secondary,
                    inner.settings.view_mode == FolderViewMode::Detailed,
                    inner.this_pc_intended_visible,
                )
            };
            let hit_header = !is_keyboard
                && is_details_mode
                && !this_pc_vis
                && hdr_hwnd.is_some_and(|h| {
                    if target_hwnd == h {
                        return true;
                    }
                    let mut rc = RECT::default();
                    unsafe { GetWindowRect(h, &mut rc) }.is_ok()
                        && pt.x >= rc.left
                        && pt.x < rc.right
                        && pt.y >= rc.top
                        && pt.y < rc.bottom
                });
            if hit_header {
                state.borrow_mut().prepare_header_context_menu(pt);
                drain_deferred_ui(&state);
                return LRESULT(0);
            }
            if target_hwnd == tv {
                if is_keyboard
                    && let Some((hitem, rc)) = state.borrow().treeview.focused_item_screen_rect()
                {
                    let kb_pt = POINT {
                        x: (rc.left + rc.right) / 2,
                        y: rc.bottom,
                    };
                    state
                        .borrow_mut()
                        .prepare_tree_context_menu_for_hitem(hitem.0, kb_pt);
                } else {
                    state.borrow_mut().prepare_tree_context_menu(pt);
                }
                drain_deferred_ui(&state);
                return LRESULT(0);
            } else if target_hwnd == lv
                || target_hwnd == this_pc_hwnd
                || target_hwnd == overlay_p
                || target_hwnd == overlay_s
                || target_hwnd == hwnd
            {
                let mut client_pt = pt;
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut client_pt);
                }
                if target_hwnd == hwnd && !is_keyboard {
                    let tab_hit = state.borrow().chrome.hit_test_tab(client_pt.x, client_pt.y);
                    if let Some(tab_idx) = tab_hit {
                        state.borrow_mut().prepare_tab_context_menu(tab_idx, pt);
                        drain_deferred_ui(&state);
                        return LRESULT(0);
                    }
                    let bread_hit = state
                        .borrow()
                        .chrome
                        .hit_test_breadcrumb(client_pt.x, client_pt.y);
                    if let Some((_, bread_loc)) = bread_hit {
                        state
                            .borrow_mut()
                            .prepare_breadcrumb_context_menu(bread_loc, pt);
                        drain_deferred_ui(&state);
                        return LRESULT(0);
                    }
                }
                let in_list = target_hwnd == lv
                    || target_hwnd == this_pc_hwnd
                    || target_hwnd == overlay_p
                    || target_hwnd == overlay_s
                    || (is_keyboard && unsafe { GetFocus() } == lv)
                    || (is_keyboard && unsafe { GetFocus() } == this_pc_hwnd)
                    || (client_pt.x >= list_rect.left
                        && client_pt.x < list_rect.right
                        && client_pt.y >= list_rect.top
                        && client_pt.y < list_rect.bottom);
                if in_list {
                    if !is_keyboard && state.borrow().list_view_intended_visible {
                        state.borrow_mut().sync_list_selection_for_context_click(pt);
                        flush_win_sync(&state);
                    }
                    state.borrow_mut().prepare_list_context_menu(pt);
                    drain_deferred_ui(&state);
                    return LRESULT(0);
                }
            }
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            let suggested = unsafe { &*(lparam.0 as *const RECT) };
            {
                let mut inner = state.borrow_mut();
                let compact = inner.settings.compact_rows;
                let palette = match inner.theme_override {
                    Some(ThemeKind::Dark) => Palette::dark(),
                    Some(ThemeKind::Light) => Palette::light(),
                    Some(ThemeKind::HighContrast) => Palette::high_contrast(),
                    None => Palette::detect(),
                };
                inner.dpi = DpiMetrics::from_dpi(new_dpi, compact, false);
                inner.theme = ThemeResources::new(palette, new_dpi);
                inner.companion_icons.clear();
                let row_h = inner.dpi.row_h;
                inner.listview.rebuild_image_list(row_h, new_dpi);
                inner.treeview.rebuild_image_list(new_dpi);
                inner.request_missing_tree_icons();
                let WindowInner {
                    ref listview,
                    ref this_pc_view,
                    ref treeview,
                    ref theme,
                    edit_address,
                    edit_filter,
                    edit_inline,
                    btn_overlay_primary,
                    btn_overlay_secondary,
                    ..
                } = *inner;
                listview.apply_theme(theme);
                this_pc_view.apply_theme(theme.palette, new_dpi);
                treeview.apply_theme(theme, row_h);
                let use_dark = theme.palette.kind == ThemeKind::Dark;
                let is_hc = theme.palette.kind == ThemeKind::HighContrast;
                for h in [
                    edit_address,
                    edit_filter,
                    edit_inline,
                    btn_overlay_primary,
                    btn_overlay_secondary,
                ] {
                    if !is_hc {
                        apply_control_theme(h, use_dark);
                    }
                }
                for h in [
                    edit_address,
                    edit_filter,
                    btn_overlay_primary,
                    btn_overlay_secondary,
                ] {
                    unsafe {
                        SendMessageW(
                            h,
                            WM_SETFONT_MSG,
                            Some(WPARAM(theme.font_body.0 as usize)),
                            Some(LPARAM(0)),
                        );
                    }
                }
                configure_inline_edit_metrics(edit_inline, theme.font_body);
            }
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            state.borrow_mut().layout_children();
            flush_win_sync(&state);
            return LRESULT(0);
        }
        WM_THEMECHANGED | WM_SYSCOLORCHANGE | WM_SETTINGCHANGE => {
            {
                let mut inner = state.borrow_mut();
                let palette = match inner.theme_override {
                    Some(ThemeKind::Dark) => Palette::dark(),
                    Some(ThemeKind::Light) => Palette::light(),
                    Some(ThemeKind::HighContrast) => Palette::high_contrast(),
                    None => Palette::detect(),
                };
                apply_immersive_dark_titlebar(hwnd, &palette);
                inner.theme = ThemeResources::new(palette, inner.dpi.dpi);
                let row_h = inner.dpi.row_h;
                let cur_dpi = inner.dpi.dpi;
                let WindowInner {
                    ref listview,
                    ref this_pc_view,
                    ref treeview,
                    ref theme,
                    edit_address,
                    edit_filter,
                    edit_inline,
                    btn_overlay_primary,
                    btn_overlay_secondary,
                    ..
                } = *inner;
                listview.apply_theme(theme);
                this_pc_view.apply_theme(theme.palette, cur_dpi);
                treeview.apply_theme(theme, row_h);
                let use_dark = theme.palette.kind == ThemeKind::Dark;
                let is_hc = theme.palette.kind == ThemeKind::HighContrast;
                for h in [
                    edit_address,
                    edit_filter,
                    edit_inline,
                    btn_overlay_primary,
                    btn_overlay_secondary,
                ] {
                    if !is_hc {
                        apply_control_theme(h, use_dark);
                    }
                }
                for h in [
                    edit_address,
                    edit_filter,
                    btn_overlay_primary,
                    btn_overlay_secondary,
                ] {
                    unsafe {
                        SendMessageW(
                            h,
                            WM_SETFONT_MSG,
                            Some(WPARAM(theme.font_body.0 as usize)),
                            Some(LPARAM(0)),
                        );
                    }
                }
                configure_inline_edit_metrics(edit_inline, theme.font_body);
                if let Some(ref ql) = inner.quicklook {
                    ql.update_theme(palette);
                }
                inner.pending_sync.repaint_main = true;
                inner.pending_sync.repaint_lv = true;
                inner.pending_sync.repaint_tv = true;
            }
            flush_win_sync(&state);
        }
        WM_CTLCOLOREDIT => {
            if let Ok(inner) = state.try_borrow() {
                let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut _);
                unsafe {
                    SetTextColor(hdc, inner.theme.palette.text);
                    windows::Win32::Graphics::Gdi::SetBkColor(hdc, inner.theme.palette.input_bg);
                }
                return LRESULT(inner.theme.brush_input.0 as isize);
            }
        }
        WM_APP_WAKE => {
            let jobs = Rc::clone(&state.borrow().jobs);
            jobs.take_wake();
            let start = qpc_now();
            let mut more = false;
            let mut dirty_paths: Vec<WidePath> = Vec::new();
            let mut unavail_paths: Vec<WidePath> = Vec::new();
            while let Some(ev) = jobs.try_recv() {
                match ev {
                    JobEvent::WatcherDirty { path } => {
                        push_unique_wide_path_ci(&mut dirty_paths, path);
                    }
                    JobEvent::WatcherUnavailable { path } => {
                        push_unique_wide_path_ci(&mut unavail_paths, path);
                    }
                    other => {
                        state.borrow_mut().handle_job_event(other);
                    }
                }
                if crate::metrics::ticks_to_us(qpc_now().saturating_sub(start)) >= 4_000 {
                    more = true;
                    break;
                }
            }
            for path in jobs.drain_watcher_dirty() {
                push_unique_wide_path_ci(&mut dirty_paths, path);
            }
            for path in jobs.drain_watcher_unavailable() {
                push_unique_wide_path_ci(&mut unavail_paths, path);
            }
            while let Some(probe) = jobs.pop_address_probe() {
                state.borrow_mut().handle_address_probe_result(probe);
            }
            for path in &dirty_paths {
                state.borrow_mut().handle_watcher_dirty(path);
            }
            for path in &unavail_paths {
                state.borrow_mut().handle_watcher_unavailable(path);
            }
            if more {
                jobs.schedule_more_drain();
            }
            drain_deferred_ui(&state);
            return LRESULT(0);
        }
        windows::Win32::UI::WindowsAndMessaging::WM_TIMER => {
            let id = wparam.0;
            if id == IDT_PENDING_OVERLAY {
                unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_PENDING_OVERLAY);
                }
                {
                    let mut inner = state.borrow_mut();
                    if let Some(ref mut refresh) = inner.refresh {
                        refresh.show_status = refresh.by_user;
                    }
                    let focus_btn = if let Some(ref mut pend) = inner.active_tab_mut().pending {
                        pend.show_overlay = true;
                        pend.focus_was_in_list
                    } else {
                        false
                    };
                    inner.refresh_chrome_and_overlays();
                    if focus_btn {
                        inner.pending_sync.focus_target = Some(inner.btn_overlay_primary);
                    }
                }
                flush_win_sync(&state);
                return LRESULT(0);
            } else if id == IDT_FILTER_DEBOUNCE {
                unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_FILTER_DEBOUNCE);
                }
                let text = get_window_text_string(state.borrow().edit_filter);
                state.borrow_mut().apply_filter_text(text);
                flush_win_sync(&state);
                return LRESULT(0);
            } else if id == IDT_REFRESH_DUE {
                unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_REFRESH_DUE);
                }
                {
                    let mut inner = state.borrow_mut();
                    // A navigation in progress replaces the list, or refreshes it if cancelled.
                    if inner.active_tab().last_dirty && inner.active_tab().pending.is_none() {
                        inner.active_folder_changed(false);
                    }
                }
                flush_win_sync(&state);
                return LRESULT(0);
            } else if id == IDT_BENCH_STEP {
                state.borrow_mut().run_next_bench_action();
                drain_deferred_ui(&state);
                return LRESULT(0);
            } else if id == IDT_BENCH_EXIT {
                unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_BENCH_EXIT);
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                return LRESULT(0);
            } else if id == IDT_DEFER_INIT {
                unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_DEFER_INIT);
                    let _ = PostMessageW(Some(hwnd), WM_APP_DEFER_INIT, WPARAM(0), LPARAM(0));
                }
                return LRESULT(0);
            } else if id == IDT_TRANSFER_SHOW {
                unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_TRANSFER_SHOW);
                }
                let maybe_launch = {
                    let inner = state.borrow();
                    if inner.transfer_win.is_none()
                        && inner.ops_is_busy()
                        && let Some(ref ops) = inner.ops_sta
                        && let Some(ctrl) = ops.active_transfer()
                    {
                        Some((ctrl, inner.theme.palette, ops.queued_count()))
                    } else {
                        None
                    }
                };
                if let Some((ctrl, palette, queued)) = maybe_launch
                    && let Some(tw) =
                        TransferProgressWindow::create_with_queued(hwnd, ctrl, palette, queued)
                {
                    state.borrow_mut().transfer_win = Some(tw);
                }
                return LRESULT(0);
            } else if id == IDT_CLICK_RENAME {
                unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_CLICK_RENAME);
                }
                let should_begin = {
                    let mut inner = state.borrow_mut();
                    let Some(pending) = inner.pending_click_rename.take() else {
                        return LRESULT(0);
                    };
                    let focus_ok = unsafe { GetFocus() } == inner.listview.hwnd;
                    let sole_ok = inner.active_tab().committed.as_ref().is_some_and(|view| {
                        matches!(view.location, Location::FsPath(_))
                            && view.selected_keys.len() == 1
                            && view.selected_keys.contains(&pending.key)
                    });
                    if pending.armed
                        && inner.window_active
                        && inner.inline_mode.is_none()
                        && !inner.in_modal_prompt
                        && focus_ok
                        && sole_ok
                    {
                        inner.begin_inline_rename();
                        true
                    } else {
                        false
                    }
                };
                if should_begin {
                    drain_deferred_ui(&state);
                    flush_win_sync(&state);
                }
                return LRESULT(0);
            } else if id == IDT_DRIVE_SPACE_REFRESH {
                if let Ok(mut inner) = state.try_borrow_mut() {
                    if inner.window_active && inner.this_pc_intended_visible {
                        inner.maybe_refresh_drives(false);
                    } else {
                        inner.sync_drive_space_refresh_timer();
                    }
                }
                return LRESULT(0);
            } else if id == IDT_DRAG_TAB_HOVER {
                unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_DRAG_TAB_HOVER);
                }
                let switched = if let Ok(mut inner) = state.try_borrow_mut() {
                    if let Some(target_tab_id) = inner.drag_hover_tab_id.take()
                        && let Some(target_idx) =
                            inner.tabs.iter().position(|t| t.tab_id == target_tab_id)
                        && target_idx != inner.active_tab
                    {
                        inner.switch_to_tab(target_idx);
                        // Keep focus unchanged during active OLE drag-and-drop.
                        inner.pending_sync.focus_target = None;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if switched {
                    flush_win_sync(&state);
                }
                return LRESULT(0);
            }
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if code == BN_CLICKED {
                match id {
                    IDC_BTN_OVERLAY_PRIMARY => {
                        let inner = state.borrow();
                        let tab = inner.active_tab();
                        let cmd = if tab.pending.is_some() {
                            Some(Command::CancelPending)
                        } else if tab.error.is_some() {
                            Some(Command::Back)
                        } else if tab.search_in_progress
                            || tab.search_error.is_some()
                            || !tab.saved_filter.is_empty()
                        {
                            Some(Command::ClearFilter)
                        } else {
                            None
                        };
                        drop(inner);
                        if let Some(c) = cmd {
                            state.borrow_mut().execute_command(c);
                        }
                    }
                    IDC_BTN_OVERLAY_SECONDARY => {
                        let is_err = state.borrow().active_tab().error.is_some();
                        if is_err {
                            state.borrow_mut().execute_command(Command::RetryNav);
                        } else {
                            state
                                .borrow_mut()
                                .execute_command(Command::ToggleSearchSubfolders);
                        }
                    }
                    _ => {}
                }
                drain_deferred_ui(&state);
                return LRESULT(0);
            } else if id == IDC_EDIT_FILTER && code == EN_CHANGE {
                let (suppressed, debounce_ms) = {
                    // Typing never arrives while the state is borrowed. That is only our own
                    // change of the text, which must not start a filter run.
                    let Ok(s) = state.try_borrow() else {
                        return LRESULT(0);
                    };
                    let ms = if s.active_tab().search_subfolders {
                        120
                    } else {
                        40
                    };
                    (s.suppress_edit_change, ms)
                };
                if !suppressed {
                    unsafe {
                        SetTimer(Some(hwnd), IDT_FILTER_DEBOUNCE, debounce_ms, None);
                    }
                }
                return LRESULT(0);
            } else if id == IDC_EDIT_INLINE && code == EN_KILLFOCUS_CODE {
                let should_commit = {
                    let inner = state.borrow();
                    !inner.in_modal_prompt && inner.inline_mode.is_some()
                };
                if should_commit {
                    state.borrow_mut().commit_inline_edit_inner();
                    drain_deferred_ui(&state);
                }
                return LRESULT(0);
            } else if id == IDC_EDIT_ADDRESS && code == EN_KILLFOCUS_CODE {
                let should_close = {
                    let inner = state.borrow();
                    !inner.in_modal_prompt && inner.address_editing
                };
                if should_close {
                    state.borrow_mut().set_address_editing(false);
                    flush_win_sync(&state);
                }
                return LRESULT(0);
            }
        }
        WM_NOTIFY => {
            let nm = unsafe { &*(lparam.0 as *const NMHDR) };
            if nm.idFrom == IDC_LISTVIEW {
                let res = unsafe { handle_listview_notify(&state, nm.code, lparam) };
                drain_deferred_ui(&state);
                return res;
            } else if nm.idFrom == IDC_TREEVIEW {
                let res = unsafe { handle_treeview_notify(&state, nm.code, lparam) };
                drain_deferred_ui(&state);
                return res;
            } else if nm.code == HDN_ENDTRACKW || nm.code == HDN_BEGINDRAG || nm.code == HDN_ENDDRAG
            {
                let is_lv_header = {
                    let lv = state.borrow().listview.hwnd;
                    let hdr_raw = unsafe { SendMessageW(lv, LVM_GETHEADER, None, None).0 };
                    hdr_raw != 0 && nm.hwndFrom == HWND(hdr_raw as *mut _)
                };
                if is_lv_header {
                    if nm.code == HDN_BEGINDRAG {
                        let nmh = unsafe { &*(lparam.0 as *const NMHEADERW) };
                        let allow = nmh.iItem > 0
                            && matches!(
                                state
                                    .borrow()
                                    .listview
                                    .column_at(nmh.iItem as usize)
                                    .map(|c| &c.kind),
                                Some(ActiveColumnKind::Builtin(_) | ActiveColumnKind::ShellProp(_))
                            );
                        return LRESULT(if allow { 0 } else { 1 });
                    } else if nm.code == HDN_ENDDRAG {
                        let nmh = unsafe { &*(lparam.0 as *const NMHEADERW) };
                        if nmh.iItem > 0 && !nmh.pitem.is_null() {
                            let hd = unsafe { &*nmh.pitem };
                            if (hd.mask.0 & HDI_ORDER.0) != 0 && hd.iOrder >= 0 {
                                let mut inner = state.borrow_mut();
                                let cols = inner.settings.effective_details_columns();
                                if let Some(reordered) =
                                    reorder_details_columns(&cols, nmh.iItem as usize, hd.iOrder)
                                {
                                    inner.deferred_ui =
                                        Some(DeferredUiAction::ReorderDetailsColumns(reordered));
                                    unsafe {
                                        let _ = PostMessageW(
                                            Some(hwnd),
                                            WM_APP_DRAIN_DEFERRED,
                                            WPARAM(0),
                                            LPARAM(0),
                                        );
                                    }
                                }
                            }
                        }
                        return LRESULT(1);
                    }
                    let mut inner = state.borrow_mut();
                    let dpi = inner.dpi.dpi;
                    let (map, legacy) = inner.listview.current_column_widths_map(dpi);
                    for (k, v) in map {
                        inner.settings.column_widths_dip.insert(k, v);
                    }
                    inner.settings.col_widths_dip = legacy;
                    inner.dirty_settings.col_widths_dip = true;
                    inner.request_settings_save();
                }
            }
        }
        WM_KEYDOWN => {
            let vk = (wparam.0 & 0xFFFF) as u16;
            if vk == VK_RETURN.0 && unsafe { GetFocus() } == state.borrow().listview.hwnd {
                state.borrow_mut().execute_command(Command::OpenFocused);
                drain_deferred_ui(&state);
                return LRESULT(0);
            }
        }
        WM_CLIPBOARDUPDATE_MSG => {
            {
                let mut inner = state.borrow_mut();
                if inner.self_clipboard_write {
                    inner.self_clipboard_write = false;
                } else if !inner.cut_paths.is_empty() {
                    inner.cut_paths.clear();
                    inner.pending_sync.repaint_lv = true;
                }
                inner.clipboard_offer = None;
                inner.refresh_chrome_only();
            }
            flush_win_sync(&state);
            return LRESULT(0);
        }
        WM_APP_UNPIN => {
            state.borrow_mut().drain_pending_unpins();
            flush_win_sync(&state);
            return LRESULT(0);
        }
        WM_APP_JUMPLIST => {
            let (exe, pins, drives, again) = {
                let mut inner = state.borrow_mut();
                inner.jump_list_posted = false;
                let again = inner.jump_list_again;
                inner.jump_list_again = false;
                inner.jump_list_at = Some(Instant::now());
                let exe = std::env::current_exe().ok().map(|path| {
                    crate::model::location::WidePath::from_os_str(path.as_os_str()).to_wide_z()
                });
                (
                    exe,
                    inner.settings.pins.clone(),
                    inner.drives.clone(),
                    again,
                )
            };
            if let Some(exe) = exe {
                let folders = query_default_pinned_folders();
                if let Ok(removed) =
                    crate::shell::jumplist::commit_jump_list(&exe, &pins, &drives, &folders)
                {
                    state.borrow_mut().apply_jump_list_removals(&removed);
                }
            }
            if again {
                state.borrow_mut().schedule_jump_list(true);
            }
            flush_win_sync(&state);
            return LRESULT(0);
        }
        WM_APP_DEFER_INIT => {
            let (lv_hwnd, tv_hwnd, this_pc_hwnd) = {
                let mut inner = state.borrow_mut();
                if inner.defer_init_done {
                    return LRESULT(0);
                }
                inner.defer_init_done = true;
                unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_DEFER_INIT);
                }
                inner.jobs.spawn_drives_discovery();
                inner.jobs.request_columns_catalog();
                if !inner.settings.pins_seeded {
                    inner.jobs.spawn_known_folders_discovery();
                }
                if unsafe { AddClipboardFormatListener(hwnd) }.is_ok() {
                    inner.clipboard_listener_registered = true;
                }
                (
                    inner.listview.hwnd,
                    inner.treeview.hwnd,
                    inner.this_pc_view.hwnd,
                )
            };
            // 1. ListView drop target (supports subfolder drop highlight, Alt-link, right-drag menu, auto-scroll)
            let weak_elig = Rc::downgrade(&state);
            let weak_res = Rc::downgrade(&state);
            let weak_drop = Rc::downgrade(&state);
            let dt = LcDropTarget::new_gated(
                lv_hwnd,
                Box::new(move || {
                    let Some(s_rc) = weak_elig.upgrade() else {
                        return false;
                    };
                    let Ok(s) = s_rc.try_borrow() else {
                        return false;
                    };
                    s.active_eligibility(false).can_drop
                }),
                Box::new(move |row_opt| {
                    let s_rc = weak_res.upgrade()?;
                    let s = s_rc.borrow();
                    let view = s.active_tab().committed.as_ref()?;
                    let Location::FsPath(ref cur_dir) = view.location else {
                        return None;
                    };
                    if let Some(row) = row_opt
                        && let Some(ei) = view.entry_index_at_row(row)
                        && view.snapshot.entries[ei].is_dir()
                    {
                        return Some((view.snapshot.entry_full_path(ei), true));
                    }
                    Some((cur_dir.clone(), false))
                }),
                Box::new(move |payload| {
                    let Some(s_rc) = weak_drop.upgrade() else {
                        return false;
                    };
                    let (ok, main_hwnd, has_deferred) = {
                        let mut s = s_rc.borrow_mut();
                        let ok = s.handle_drop_payload(payload);
                        (ok, s.hwnd, s.deferred_ui.is_some())
                    };
                    if has_deferred {
                        unsafe {
                            let _ = PostMessageW(
                                Some(main_hwnd),
                                WM_APP_DRAIN_DEFERRED,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                    ok
                }),
            );
            let dt_obj = windows::core::ComObject::new(dt);
            let dt_iface: windows::Win32::System::Ole::IDropTarget = dt_obj.to_interface();
            if unsafe { RegisterDragDrop(lv_hwnd, &dt_iface) }.is_ok() {
                state.borrow_mut().drop_registered = true;
            }

            // 2. TreeView drop target (pin slots + pins/drives/expanded folders)
            let w_tv_res = Rc::downgrade(&state);
            let w_tv_hover = Rc::downgrade(&state);
            let w_tv_drop = Rc::downgrade(&state);
            let tv_dt = TreeDropTarget::new(
                Box::new(|| true),
                Box::new(move |screen_pt, sources| {
                    let s_rc = w_tv_res.upgrade()?;
                    let s = s_rc.try_borrow().ok()?;
                    let mut pt = screen_pt;
                    unsafe {
                        let _ = ScreenToClient(s.treeview.hwnd, &mut pt);
                    }
                    match s.treeview.hit_test_drop_zone(pt.x, pt.y)? {
                        TreeDropZone::PinSlot {
                            slot,
                            anchor_hitem,
                            after,
                        } => {
                            if s.all_sources_known_non_dirs_in_active_tab(sources) {
                                None
                            } else {
                                Some(TreeDropTargetKind::PinSlot {
                                    slot,
                                    anchor_hitem,
                                    after,
                                })
                            }
                        }
                        TreeDropZone::FolderRow { path, hitem } => {
                            Some(TreeDropTargetKind::FolderRow { path, hitem })
                        }
                    }
                }),
                Box::new(move |hover| {
                    let Some(s_rc) = w_tv_hover.upgrade() else {
                        return;
                    };
                    let Ok(s) = s_rc.try_borrow() else {
                        return;
                    };
                    match hover {
                        Some(TreeDropTargetKind::PinSlot {
                            anchor_hitem,
                            after,
                            ..
                        }) => {
                            s.treeview.clear_drop_highlight();
                            s.treeview
                                .set_insert_mark(anchor_hitem, after, s.theme.palette.focus);
                        }
                        Some(TreeDropTargetKind::FolderRow { hitem, .. }) => {
                            s.treeview.clear_insert_mark();
                            s.treeview.set_drop_highlight(hitem);
                        }
                        None => {
                            s.treeview.clear_insert_mark();
                            s.treeview.clear_drop_highlight();
                        }
                    }
                }),
                Box::new(move |outcome| {
                    let Some(s_rc) = w_tv_drop.upgrade() else {
                        return false;
                    };
                    let (ok, main_hwnd, has_deferred) = {
                        let mut s = s_rc.borrow_mut();
                        let ok = match outcome {
                            TreeDropOutcome::PinFolders { sources, slot } => {
                                s.handle_pin_folder_drop(sources, slot)
                            }
                            TreeDropOutcome::Transfer(payload) => s.handle_drop_payload(payload),
                        };
                        (ok, s.hwnd, s.deferred_ui.is_some())
                    };
                    if has_deferred {
                        unsafe {
                            let _ = PostMessageW(
                                Some(main_hwnd),
                                WM_APP_DRAIN_DEFERRED,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                    ok
                }),
            );
            let tv_dt_iface: windows::Win32::System::Ole::IDropTarget =
                windows::core::ComObject::new(tv_dt).to_interface();
            if unsafe { RegisterDragDrop(tv_hwnd, &tv_dt_iface) }.is_ok() {
                state.borrow_mut().tree_drop_registered = true;
            }

            // 3. This PC view drop target (drive tiles)
            let w_pc_res = Rc::downgrade(&state);
            let w_pc_drop = Rc::downgrade(&state);
            let pc_dt = SimpleDropTarget::new(
                Box::new(|| true),
                Box::new(move |screen_pt| {
                    let s_rc = w_pc_res.upgrade()?;
                    let s = s_rc.try_borrow().ok()?;
                    let mut pt = screen_pt;
                    unsafe {
                        let _ = ScreenToClient(s.this_pc_view.hwnd, &mut pt);
                    }
                    s.this_pc_view.drive_root_at_client_pt(pt.x, pt.y)
                }),
                Box::new(|_| {}),
                Box::new(move |payload| {
                    let Some(s_rc) = w_pc_drop.upgrade() else {
                        return false;
                    };
                    let (ok, main_hwnd, has_deferred) = {
                        let mut s = s_rc.borrow_mut();
                        let ok = s.handle_drop_payload(payload);
                        (ok, s.hwnd, s.deferred_ui.is_some())
                    };
                    if has_deferred {
                        unsafe {
                            let _ = PostMessageW(
                                Some(main_hwnd),
                                WM_APP_DRAIN_DEFERRED,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                    ok
                }),
            );
            let pc_dt_iface: windows::Win32::System::Ole::IDropTarget =
                windows::core::ComObject::new(pc_dt).to_interface();
            if unsafe { RegisterDragDrop(this_pc_hwnd, &pc_dt_iface) }.is_ok() {
                state.borrow_mut().this_pc_drop_registered = true;
            }

            // 4. Main window chrome drop target (tabs + breadcrumb segments)
            let w_ch_res = Rc::downgrade(&state);
            let w_ch_hover = Rc::downgrade(&state);
            let w_ch_drop = Rc::downgrade(&state);
            let ch_dt = SimpleDropTarget::new(
                Box::new(|| true),
                Box::new(move |screen_pt| {
                    let s_rc = w_ch_res.upgrade()?;
                    let s = s_rc.try_borrow().ok()?;
                    let mut pt = screen_pt;
                    unsafe {
                        let _ = ScreenToClient(s.hwnd, &mut pt);
                    }
                    if let Some(tab_idx) = s.chrome.hit_test_tab(pt.x, pt.y) {
                        return s
                            .tabs
                            .get(tab_idx)
                            .and_then(|t| t.visible_location().as_fs_path().cloned());
                    }
                    if let Some((_, Location::FsPath(wp))) =
                        s.chrome.hit_test_breadcrumb(pt.x, pt.y)
                    {
                        return Some(wp);
                    }
                    None
                }),
                Box::new(move |opt_screen_pt| {
                    if let Some(s_rc) = w_ch_hover.upgrade()
                        && let Ok(mut s) = s_rc.try_borrow_mut()
                    {
                        s.update_drag_chrome_hover(opt_screen_pt);
                    }
                }),
                Box::new(move |payload| {
                    let Some(s_rc) = w_ch_drop.upgrade() else {
                        return false;
                    };
                    let (ok, main_hwnd, has_deferred) = {
                        let mut s = s_rc.borrow_mut();
                        let ok = s.handle_drop_payload(payload);
                        (ok, s.hwnd, s.deferred_ui.is_some())
                    };
                    if has_deferred {
                        unsafe {
                            let _ = PostMessageW(
                                Some(main_hwnd),
                                WM_APP_DRAIN_DEFERRED,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                    ok
                }),
            );
            let ch_dt_iface: windows::Win32::System::Ole::IDropTarget =
                windows::core::ComObject::new(ch_dt).to_interface();
            if unsafe { RegisterDragDrop(hwnd, &ch_dt_iface) }.is_ok() {
                state.borrow_mut().main_drop_registered = true;
            }
            return LRESULT(0);
        }
        WM_APP_DRAIN_DEFERRED => {
            drain_deferred_ui(&state);
            return LRESULT(0);
        }
        WM_APP_QUICKLOOK_STEP => {
            let delta = if wparam.0 == 0 { -1 } else { 1 };
            state.borrow_mut().step_quicklook(delta);
            flush_win_sync(&state);
            return LRESULT(0);
        }
        WM_APP_QUICKLOOK_OPEN => {
            {
                let mut inner = state.borrow_mut();
                inner.close_quicklook();
                inner.execute_command(Command::OpenFocused);
            }
            drain_deferred_ui(&state);
            flush_win_sync(&state);
            return LRESULT(0);
        }
        WM_APP_QUICKLOOK_CLOSE => {
            state.borrow_mut().close_quicklook();
            flush_win_sync(&state);
            return LRESULT(0);
        }
        WM_APP_OPS_DONE => {
            state.borrow_mut().handle_ops_done();
            finish_pasted_cuts(&state);
            if !state.borrow().ops_is_busy() {
                // Lets a shutdown that waited for the operation go on.
                unsafe {
                    let _ = ShutdownBlockReasonDestroy(hwnd);
                }
            }
            drain_deferred_ui(&state);
            return LRESULT(0);
        }
        WM_APP_OPS_CONFLICT => {
            let pending = {
                let inner = state.borrow();
                inner
                    .ops_sta
                    .as_ref()
                    .and_then(|ops| ops.active_transfer())
                    .and_then(|ctrl| ctrl.take_pending_conflict().map(|p| (ctrl, p)))
            };
            if let Some((ctrl, prompt)) = pending {
                state.borrow_mut().deferred_ui =
                    Some(DeferredUiAction::ResolveTransferConflict(ctrl, prompt));
                drain_deferred_ui(&state);
            }
            return LRESULT(0);
        }
        WM_APP_OPS_LOCKED => {
            let pending = {
                let inner = state.borrow();
                inner
                    .ops_sta
                    .as_ref()
                    .and_then(|ops| ops.active_transfer())
                    .and_then(|ctrl| ctrl.take_pending_locked_file().map(|p| (ctrl, p)))
            };
            if let Some((ctrl, prompt)) = pending {
                state.borrow_mut().deferred_ui =
                    Some(DeferredUiAction::ResolveLockedFile(ctrl, prompt));
                drain_deferred_ui(&state);
            }
            return LRESULT(0);
        }
        WM_APP_UPDATE_RESULT => {
            state.borrow_mut().handle_update_check_events();
            drain_deferred_ui(&state);
            return LRESULT(0);
        }
        WM_APP_UPDATE_INSTALLED => {
            let relaunch_exe = state.borrow_mut().handle_update_install_events();
            if let Some(exe) = relaunch_exe {
                let args = {
                    let mut inner = state.borrow_mut();
                    save_session(&mut inner);
                    update::relaunch_args(
                        &inner.tab_strings(),
                        inner.active_tab,
                        inner.settings_override.as_deref(),
                    )
                };
                // The new window reads its placement from the settings.
                flush_settings_outside(&state, SETTINGS_FLUSH_TIMEOUT);
                match update::relaunch(&exe, &args) {
                    Ok(()) => unsafe {
                        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    },
                    Err(err) => {
                        let mut inner = state.borrow_mut();
                        inner.status_banner_notice = None;
                        inner.deferred_ui = Some(DeferredUiAction::MessageError {
                            title: "Update failed".to_string(),
                            msg: err,
                        });
                    }
                }
            }
            drain_deferred_ui(&state);
            return LRESULT(0);
        }
        WM_APP_SAVE_SETTINGS => {
            {
                let mut inner = state.borrow_mut();
                if wparam.0 == SETTINGS_SAVE_FAILED {
                    let error = inner.settings_saver.as_ref().and_then(|s| s.last_error());
                    if let Some(error) = error {
                        let current = inner.status_banner_notice.take();
                        inner.status_banner_notice = Some(notice_with_error(current, &error));
                        inner.layout_children();
                        inner.pending_sync.repaint_main = true;
                    }
                } else {
                    inner.settings_save_posted = false;
                    submit_settings(&mut inner, false);
                }
            }
            flush_win_sync(&state);
            return LRESULT(0);
        }
        WM_APP_THIS_PC => {
            state.borrow_mut().handle_this_pc_action(wparam.0, lparam.0);
            drain_deferred_ui(&state);
            flush_win_sync(&state);
            return LRESULT(0);
        }
        WM_CLOSE => {
            if state.borrow().ops_is_busy() {
                state.borrow_mut().deferred_ui = Some(DeferredUiAction::ConfirmCloseWhileBusy);
                drain_deferred_ui(&state);
                return LRESULT(0);
            }
            // Starts saving now. `shutdown` waits for it once the window is gone.
            save_session(&mut state.borrow_mut());
        }
        WM_QUERYENDSESSION => {
            // Windows can ask from inside one of our own calls, and a panic here would answer
            // "no" and hold up the shutdown.
            if state.try_borrow().is_ok_and(|inner| inner.ops_is_busy()) {
                unsafe {
                    let _ = ShutdownBlockReasonCreate(hwnd, SHUTDOWN_BLOCK_REASON);
                }
                return LRESULT(0);
            }
            return LRESULT(1);
        }
        WM_ENDSESSION => {
            unsafe {
                let _ = ShutdownBlockReasonDestroy(hwnd);
            }
            // Zero means that the shutdown was cancelled, and the app goes on as before.
            // Otherwise Windows ends the process at any time after this returns.
            if wparam.0 != 0 {
                let saving = state
                    .try_borrow_mut()
                    .map(|mut inner| save_session(&mut inner))
                    .is_ok();
                if saving {
                    flush_settings_outside(&state, SESSION_END_FLUSH_TIMEOUT);
                }
            }
            return LRESULT(0);
        }
        WM_DESTROY => {
            let (
                lv_hwnd,
                tv_hwnd,
                pc_hwnd,
                drop_reg,
                tree_drop_reg,
                pc_drop_reg,
                main_drop_reg,
                clip_reg,
                transfer_win,
                quicklook_win,
            ) = {
                let mut inner = state.borrow_mut();
                inner.watcher.take();
                if let Some(ref m) = inner.metrics {
                    m.record("exit_ready", None, None, None, None);
                }
                (
                    inner.listview.hwnd,
                    inner.treeview.hwnd,
                    inner.this_pc_view.hwnd,
                    inner.drop_registered,
                    inner.tree_drop_registered,
                    inner.this_pc_drop_registered,
                    inner.main_drop_registered,
                    inner.clipboard_listener_registered,
                    inner.transfer_win.take(),
                    inner.quicklook.take(),
                )
            };
            if let Some(ql) = quicklook_win {
                ql.close();
            }
            if let Some(tw) = transfer_win {
                tw.close();
            }
            unsafe {
                if drop_reg {
                    let _ = RevokeDragDrop(lv_hwnd);
                }
                if tree_drop_reg {
                    let _ = RevokeDragDrop(tv_hwnd);
                }
                if pc_drop_reg {
                    let _ = RevokeDragDrop(pc_hwnd);
                }
                if main_drop_reg {
                    let _ = RevokeDragDrop(hwnd);
                }
                if clip_reg {
                    let _ = RemoveClipboardFormatListener(hwnd);
                }
                let _ = KillTimer(Some(hwnd), IDT_PENDING_OVERLAY);
                let _ = KillTimer(Some(hwnd), IDT_FILTER_DEBOUNCE);
                let _ = KillTimer(Some(hwnd), IDT_BENCH_STEP);
                let _ = KillTimer(Some(hwnd), IDT_BENCH_EXIT);
                let _ = KillTimer(Some(hwnd), IDT_DEFER_INIT);
                let _ = KillTimer(Some(hwnd), IDT_TRANSFER_SHOW);
                let _ = KillTimer(Some(hwnd), IDT_CLICK_RENAME);
                let _ = KillTimer(Some(hwnd), IDT_REFRESH_DUE);
                let prop_w: Vec<u16> = format!("{PROP_IS_BENCH_OR_TEST}\0")
                    .encode_utf16()
                    .collect();
                let _ = RemovePropW(hwnd, PCWSTR(prop_w.as_ptr()));
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = Rc::from_raw(ptr);
                PostQuitMessage(0);
            }
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe fn handle_treeview_notify(
    state: &Rc<RefCell<WindowInner>>,
    code: u32,
    lparam: LPARAM,
) -> LRESULT {
    match code {
        TVN_BEGINDRAGW => {
            let nmtv = unsafe { &*(lparam.0 as *const NMTREEVIEWW) };
            let capture_hwnd = {
                let Ok(mut inner) = state.try_borrow_mut() else {
                    return LRESULT(0);
                };
                if inner
                    .treeview
                    .pin_path_at_point(nmtv.ptDrag.x, nmtv.ptDrag.y)
                    .is_some()
                {
                    return LRESULT(0);
                }
                let hitem = nmtv.itemNew.hItem.0;
                let Some(meta) = inner.treeview.node_by_hitem(hitem) else {
                    return LRESULT(0);
                };
                if let TreeNodeKind::Pin { index, .. } = meta.kind
                    && inner.settings.pins.len() > 1
                {
                    let (slot, anchor_hitem, after) = inner
                        .treeview
                        .pin_reorder_slot_at_client_y(nmtv.ptDrag.y)
                        .unwrap_or((index, hitem, false));
                    inner.pin_drag = Some(PinDragState {
                        source_idx: index,
                        drop_slot: slot,
                    });
                    inner
                        .treeview
                        .set_insert_mark(anchor_hitem, after, inner.theme.palette.focus);
                    Some(inner.hwnd)
                } else {
                    None
                }
            };
            if let Some(main_hwnd) = capture_hwnd {
                unsafe {
                    SetCapture(main_hwnd);
                }
            }
            LRESULT(0)
        }
        TVN_ITEMEXPANDINGW => {
            let nmtv = unsafe { &*(lparam.0 as *const NMTREEVIEWW) };
            // Borrowed means that the tree is being expanded by `TreeViewController` itself, which
            // has the children already. Loading them again would be wrong.
            let Ok(mut inner) = state.try_borrow_mut() else {
                return LRESULT(0);
            };
            let jobs = Rc::clone(&inner.jobs);
            LRESULT(inner.treeview.handle_expanding(nmtv, &jobs))
        }
        TVN_ITEMEXPANDEDW => {
            let nmtv = unsafe { &*(lparam.0 as *const NMTREEVIEWW) };
            // Borrowed: see TVN_ITEMEXPANDINGW. Only the user collapses an item with TVE_COLLAPSE.
            if let Ok(mut inner) = state.try_borrow_mut() {
                inner.treeview.handle_expanded(nmtv);
            }
            LRESULT(0)
        }
        TVN_SELCHANGEDW => {
            let nmtv = unsafe { &*(lparam.0 as *const NMTREEVIEWW) };
            let Ok(mut inner) = state.try_borrow_mut() else {
                return LRESULT(0);
            };
            if inner.treeview.suppressing_sel {
                return LRESULT(0);
            }
            // Check if click was on chevron button; if so, do NOT navigate (SPEC §2)
            let mut pt = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
                let _ = ScreenToClient(inner.treeview.hwnd, &mut pt);
            }
            let mut ht = TVHITTESTINFO {
                pt,
                ..Default::default()
            };
            unsafe {
                SendMessageW(
                    inner.treeview.hwnd,
                    TVM_HITTEST,
                    None,
                    Some(LPARAM(&mut ht as *mut _ as isize)),
                );
            }
            if (ht.flags & TVHT_ONITEMBUTTON) != Default::default() {
                return LRESULT(0);
            }
            if nmtv.action == TVC_BYMOUSE
                && let Some(path) = inner.treeview.pin_path_at_point(pt.x, pt.y)
            {
                inner.queue_unpin_path(path);
                return LRESULT(0);
            }

            let hitem = nmtv.itemNew.hItem.0;
            let Some(meta) = inner.treeview.node_by_hitem(hitem).cloned() else {
                return LRESULT(0);
            };
            match meta.kind {
                TreeNodeKind::PinnedHeader => {}
                TreeNodeKind::Pin { path, .. }
                | TreeNodeKind::Drive { path, .. }
                | TreeNodeKind::Folder { path } => {
                    let active = inner.active_tab;
                    inner.start_navigation(active, Location::FsPath(path), None, None);
                }
                TreeNodeKind::ThisPc => {
                    let active = inner.active_tab;
                    inner.start_navigation(active, Location::ThisPc, None, None);
                }
                TreeNodeKind::RecycleBin => {
                    let active = inner.active_tab;
                    inner.start_navigation(active, Location::RecycleBin, None, None);
                }
                TreeNodeKind::More {
                    parent_id,
                    dir,
                    offset,
                } => {
                    inner.jobs.spawn_tree_children(parent_id, dir, offset);
                }
            }
            LRESULT(0)
        }
        NM_CLICK => {
            let Ok(mut inner) = state.try_borrow_mut() else {
                return LRESULT(0);
            };
            let pos = unsafe { GetMessagePos() };
            let mut pt = POINT {
                x: (pos & 0xFFFF) as i16 as i32,
                y: ((pos >> 16) & 0xFFFF) as i16 as i32,
            };
            unsafe {
                let _ = ScreenToClient(inner.treeview.hwnd, &mut pt);
            }
            if let Some(path) = inner.treeview.pin_path_at_point(pt.x, pt.y) {
                inner.queue_unpin_path(path);
                return LRESULT(1);
            }
            LRESULT(0)
        }
        NM_CUSTOMDRAW => {
            let cd = unsafe { &mut *(lparam.0 as *mut NMTVCUSTOMDRAW) };
            let Ok(inner) = state.try_borrow() else {
                return LRESULT(windows::Win32::UI::Controls::CDRF_DODEFAULT as isize);
            };
            LRESULT(inner.treeview.handle_custom_draw(cd, &inner.theme))
        }
        _ => LRESULT(0),
    }
}

unsafe fn handle_listview_notify(
    state: &Rc<RefCell<WindowInner>>,
    code: u32,
    lparam: LPARAM,
) -> LRESULT {
    let _ = WM_APP;
    match code {
        LVN_GETDISPINFOW => {
            let disp = unsafe { &mut *(lparam.0 as *mut NMLVDISPINFOW) };
            let Ok(mut inner) = state.try_borrow_mut() else {
                return LRESULT(0);
            };
            let dpi = inner.dpi.dpi;
            let jobs = Rc::clone(&inner.jobs);
            let WindowInner {
                ref mut listview,
                ref tabs,
                active_tab,
                ref icon_cache,
                ..
            } = *inner;
            if let Some(ref view) = tabs[active_tab].committed {
                listview.handle_get_disp_info(disp, view, icon_cache, &jobs, dpi);
            }
            LRESULT(0)
        }
        LVN_ODCACHEHINT => {
            let hint = unsafe { &*(lparam.0 as *const NMLVCACHEHINT) };
            let Ok(mut inner) = state.try_borrow_mut() else {
                return LRESULT(0);
            };
            let dpi = inner.dpi.dpi;
            let jobs = Rc::clone(&inner.jobs);
            {
                let WindowInner {
                    ref mut listview,
                    ref tabs,
                    active_tab,
                    ref icon_cache,
                    ..
                } = *inner;
                if let Some(ref view) = tabs[active_tab].committed {
                    listview.handle_cache_hint(hint, view, icon_cache, &jobs, dpi);
                }
            }
            inner.request_visible_thumbnails();
            inner.request_visible_shell_props();
            inner.sync_scroll_top_pill();
            LRESULT(0)
        }
        LVN_ENDSCROLL => {
            if let Ok(mut inner) = state.try_borrow_mut() {
                inner.cancel_pending_click_rename();
                inner.request_visible_thumbnails();
                inner.request_visible_shell_props();
                inner.sync_scroll_top_pill();
            }
            LRESULT(0)
        }
        LVN_ODFINDITEMW => {
            let find = unsafe { &*(lparam.0 as *const NMLVFINDITEMW) };
            let Ok(inner) = state.try_borrow() else {
                return LRESULT(-1);
            };
            if let Some(ref view) = inner.active_tab().committed {
                return LRESULT(inner.listview.handle_od_find_item(find, view));
            }
            LRESULT(-1)
        }
        LVN_ODSTATECHANGED => {
            let od = unsafe { &*(lparam.0 as *const NMLVODSTATECHANGE) };
            let Ok(mut inner) = state.try_borrow_mut() else {
                return LRESULT(0);
            };
            if inner.listview.suppressing_sel_events || inner.pending_sync.replaces_selection() {
                return LRESULT(0);
            }
            let idx = inner.active_tab;
            let WindowInner {
                ref listview,
                ref mut tabs,
                ..
            } = *inner;
            if let Some(ref mut view) = tabs[idx].committed {
                listview.handle_od_state_changed(od, view);
            }
            let cancel_click = inner.pending_click_rename.as_ref().is_some_and(|p| {
                p.armed
                    || inner.active_tab().committed.as_ref().is_none_or(|v| {
                        v.selected_keys.len() != 1 || !v.selected_keys.contains(&p.key)
                    })
            });
            if cancel_click {
                inner.cancel_pending_click_rename();
            }
            inner.refresh_chrome_only();
            LRESULT(0)
        }
        LVN_ITEMCHANGED => {
            let nmlv = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
            let Ok(mut inner) = state.try_borrow_mut() else {
                return LRESULT(0);
            };
            if inner.listview.suppressing_sel_events || inner.pending_sync.replaces_selection() {
                return LRESULT(0);
            }
            let idx = inner.active_tab;
            let WindowInner {
                ref listview,
                ref mut tabs,
                ..
            } = *inner;
            if let Some(ref mut view) = tabs[idx].committed {
                if nmlv.iItem == -1 {
                    listview.read_selected_rows_into_model(view);
                } else if let Some(ei) = view.entry_index_at_row(nmlv.iItem as usize) {
                    let key = view.snapshot.entry_key(ei);
                    let sel_now =
                        (nmlv.uNewState & windows::Win32::UI::Controls::LVIS_SELECTED.0) != 0;
                    let sel_old =
                        (nmlv.uOldState & windows::Win32::UI::Controls::LVIS_SELECTED.0) != 0;
                    if sel_now != sel_old {
                        if sel_now {
                            view.selected_keys.insert(key.clone());
                        } else {
                            view.selected_keys.remove(&key);
                        }
                    }
                    if (nmlv.uNewState & windows::Win32::UI::Controls::LVIS_FOCUSED.0) != 0 {
                        view.focused_key = Some(key);
                    }
                }
            }
            let cancel_click = inner.pending_click_rename.as_ref().is_some_and(|p| {
                p.armed
                    || inner.active_tab().committed.as_ref().is_none_or(|v| {
                        v.selected_keys.len() != 1
                            || !v.selected_keys.contains(&p.key)
                            || v.focused_key.as_ref() != Some(&p.key)
                    })
            });
            if cancel_click {
                inner.cancel_pending_click_rename();
            }
            inner.refresh_chrome_only();
            inner.update_quicklook_for_focused();
            LRESULT(0)
        }
        LVN_COLUMNCLICK => {
            let nmlv = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
            let col = {
                let Ok(inner) = state.try_borrow() else {
                    return LRESULT(0);
                };
                inner.listview.column_sort_at(nmlv.iSubItem.max(0) as usize)
            };
            if let Some(c) = col {
                state.borrow_mut().execute_command(Command::SortBy(c));
            } else {
                let mut inner = state.borrow_mut();
                inner.status_banner_notice = Some(
                    "Fast sorting is available for Name, Date, Type, Size, Attributes, and Extension columns."
                        .to_string(),
                );
                inner.refresh_chrome_only();
            }
            LRESULT(0)
        }
        LVN_ITEMACTIVATE => {
            let mut inner = state.borrow_mut();
            inner.cancel_pending_click_rename();
            inner.execute_command(Command::OpenFocused);
            LRESULT(0)
        }
        LVN_BEGINDRAG => {
            let mut inner = state.borrow_mut();
            inner.cancel_pending_click_rename();
            let in_flight = inner.in_flight_ops();
            let elig =
                CommandEligibility::compute_with_in_flight(inner.active_tab(), false, &in_flight);
            let sources = if elig.can_drag {
                capture_conflict_free_selection(inner.active_tab(), &in_flight, false)
                    .map(|c| c.sources)
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            drop(inner);
            if !sources.is_empty() {
                state.borrow_mut().deferred_ui = Some(DeferredUiAction::StartDrag(sources));
            }
            LRESULT(0)
        }
        NM_CLICK => {
            let nmia = unsafe { &*(lparam.0 as *const NMITEMACTIVATE) };
            let Ok(mut inner) = state.try_borrow_mut() else {
                return LRESULT(0);
            };
            if let Some(root) = inner
                .listview
                .eject_root_at_point(nmia.ptAction.x, nmia.ptAction.y)
            {
                inner.cancel_pending_click_rename();
                inner.queue_eject(root);
                drop(inner);
                drain_deferred_ui(state);
                return LRESULT(0);
            }
            let focus_in_list = unsafe { GetFocus() } == inner.listview.hwnd;
            let drag_cx = unsafe { GetSystemMetrics(SM_CXDRAG) };
            let drag_cy = unsafe { GetSystemMetrics(SM_CYDRAG) };
            let (sel_count, sole_matches) = if let (Some(p), Some(view)) = (
                inner.pending_click_rename.as_ref(),
                inner.active_tab().committed.as_ref(),
            ) {
                (
                    view.selected_keys.len(),
                    view.selected_keys.contains(&p.key),
                )
            } else {
                (0, false)
            };
            let arm = inner.pending_click_rename.as_ref().is_some_and(|p| {
                should_arm_click_rename_on_nm_click(
                    p,
                    nmia.iItem,
                    nmia.ptAction,
                    drag_cx,
                    drag_cy,
                    focus_in_list,
                    sel_count,
                    sole_matches,
                )
            });
            if arm {
                if let Some(ref mut p) = inner.pending_click_rename {
                    p.armed = true;
                }
                let delay_ms = unsafe { GetDoubleClickTime() }.clamp(250, 750);
                unsafe {
                    SetTimer(Some(inner.hwnd), IDT_CLICK_RENAME, delay_ms, None);
                }
            } else {
                inner.cancel_pending_click_rename();
            }
            LRESULT(0)
        }
        NM_RCLICK => {
            let nmia = unsafe { &*(lparam.0 as *const NMITEMACTIVATE) };
            if let Ok(mut inner) = state.try_borrow_mut() {
                let mut screen_pt = nmia.ptAction;
                unsafe {
                    let _ = ClientToScreen(inner.listview.hwnd, &mut screen_pt);
                }
                inner.sync_list_selection_for_context_click(screen_pt);
            }
            LRESULT(0)
        }
        NM_CUSTOMDRAW => {
            let cd = unsafe { &mut *(lparam.0 as *mut NMLVCUSTOMDRAW) };
            let Ok(inner) = state.try_borrow() else {
                return LRESULT(windows::Win32::UI::Controls::CDRF_DODEFAULT as isize);
            };
            let list_focus = unsafe { GetFocus() == inner.listview.hwnd } && inner.window_active;
            let res = inner.listview.handle_custom_draw(
                cd,
                &inner.theme,
                &inner.cut_paths,
                inner.active_tab().committed.as_ref(),
                list_focus,
            );
            LRESULT(res)
        }
        _ => LRESULT(0),
    }
}
