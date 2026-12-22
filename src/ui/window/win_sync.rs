//! Changes to the window's controls, collected while the state is borrowed and applied after that.

use super::*;

const EM_SETCUEBANNER_MSG: u32 = 0x1501;

#[derive(Clone, Default)]
pub(super) struct PendingLvSync {
    pub(super) count: usize,
    pub(super) invalidate: bool,
    pub(super) reset_scroll: bool,
    pub(super) sort: Option<SortSpec>,
    pub(super) selection: Option<SelectionSyncPlan>,
}

#[derive(Clone)]
pub(super) struct PendingChildLayout {
    pub(super) col_widths: Vec<i32>,
    pub(super) lv_rect: RECT,
    pub(super) tree_rect: Option<RECT>,
    pub(super) addr_rect: Option<RECT>,
    pub(super) filter_rect: Option<RECT>,
    pub(super) overlay_primary_rect: RECT,
    pub(super) overlay_secondary_rect: RECT,
    pub(super) filter_cue: String,
    pub(super) buttons_for_tips: Vec<(RECT, &'static str)>,
}

#[derive(Default)]
pub(super) struct PendingWinSync {
    pub(super) title: Option<String>,
    pub(super) address_edit_text: Option<String>,
    pub(super) lv_sync: Option<PendingLvSync>,
    pub(super) lv_visible: Option<bool>,
    pub(super) this_pc_visible: Option<bool>,
    pub(super) overlay_primary: Option<(String, bool)>,
    pub(super) overlay_secondary: Option<(String, bool)>,
    pub(super) layout: Option<PendingChildLayout>,
    pub(super) focus_target: Option<HWND>,
    pub(super) inline_show: Option<(RECT, String, usize, usize)>,
    pub(super) inline_hide: bool,
    pub(super) repaint_main: bool,
    /// Only the bars above the list, or only the status bar.
    pub(super) repaint_top_bars: bool,
    pub(super) repaint_status_bar: bool,
    pub(super) repaint_lv: bool,
    pub(super) repaint_this_pc: bool,
    pub(super) repaint_tv: bool,
    repaint_filter: bool,
    pub(super) force_update_window: bool,
    pub(super) close_quicklook: Option<QuickLookWindow>,
    pub(super) close_transfer_win: Option<TransferProgressWindow>,
}

impl PendingWinSync {
    /// Whether the list control is about to get the model's selection. Until then its rows may be
    /// those of another list, so its selection events say nothing about the model.
    pub(super) fn replaces_selection(&self) -> bool {
        self.lv_sync
            .as_ref()
            .is_some_and(|sync| sync.selection.is_some())
    }

    fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.address_edit_text.is_none()
            && self.lv_sync.is_none()
            && self.lv_visible.is_none()
            && self.this_pc_visible.is_none()
            && self.overlay_primary.is_none()
            && self.overlay_secondary.is_none()
            && self.layout.is_none()
            && self.focus_target.is_none()
            && self.inline_show.is_none()
            && !self.inline_hide
            && !self.repaint_main
            && !self.repaint_top_bars
            && !self.repaint_status_bar
            && !self.repaint_lv
            && !self.repaint_this_pc
            && !self.repaint_tv
            && !self.repaint_filter
            && !self.force_update_window
            && self.close_quicklook.is_none()
            && self.close_transfer_win.is_none()
    }
}

fn move_hwnd(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            x,
            y,
            w.max(1),
            h.max(1),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

pub(super) fn flush_win_sync(state: &Rc<RefCell<WindowInner>>) {
    let (
        hwnd_main,
        hwnd_lv,
        hwnd_this_pc,
        hwnd_tv,
        hwnd_address,
        hwnd_filter,
        hwnd_inline,
        hwnd_overlay_p,
        hwnd_overlay_s,
        hwnd_tooltip,
        old_tip_count,
        list_view_intended_visible,
        this_pc_intended_visible,
        (top_bars_end, status_bar_start),
        mut sync,
    ) = {
        let Ok(mut inner) = state.try_borrow_mut() else {
            return;
        };
        if inner.pending_sync.is_empty() {
            return;
        }
        let sync = std::mem::take(&mut inner.pending_sync);
        if sync.lv_sync.is_some() {
            // Until it is applied below, the control's rows may not be those of the model.
            inner.listview.suppressing_sel_events = true;
        }
        (
            inner.hwnd,
            inner.listview.hwnd,
            inner.this_pc_view.hwnd,
            inner.treeview.hwnd,
            inner.edit_address,
            inner.edit_filter,
            inner.edit_inline,
            inner.btn_overlay_primary,
            inner.btn_overlay_secondary,
            inner.tooltip,
            inner.tooltip_count,
            inner.list_view_intended_visible,
            inner.this_pc_intended_visible,
            // The lines between the bars and the list belong to the bars.
            (inner.chrome.content_top, inner.chrome.status_top - 1),
            sync,
        )
    };

    if let Some(title) = sync.title {
        let w: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let _ = SetWindowTextW(hwnd_main, PCWSTR(w.as_ptr()));
        }
    }

    if let Some(addr_text) = sync.address_edit_text {
        let w: Vec<u16> = addr_text.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let _ = SetWindowTextW(hwnd_address, PCWSTR(w.as_ptr()));
        }
    }

    if let Some(lay) = sync.layout {
        let pos_show = |h: HWND, r: RECT, top: bool| {
            let w = (r.right - r.left).max(0);
            let h_px = (r.bottom - r.top).max(0);
            let insert_after = if top { Some(HWND_TOP) } else { None };
            let mut flags = SWP_NOACTIVATE | SWP_SHOWWINDOW;
            if !top {
                flags |= SWP_NOZORDER;
            }
            unsafe {
                let _ = SetWindowPos(h, insert_after, r.left, r.top, w, h_px, flags);
            }
        };

        if let Some(tr) = lay.tree_rect {
            pos_show(hwnd_tv, tr, false);
        } else {
            show_hwnd(hwnd_tv, false);
        }

        move_hwnd(
            hwnd_lv,
            lay.lv_rect.left,
            lay.lv_rect.top,
            lay.lv_rect.right - lay.lv_rect.left,
            lay.lv_rect.bottom - lay.lv_rect.top,
        );
        move_hwnd(
            hwnd_this_pc,
            lay.lv_rect.left,
            lay.lv_rect.top,
            lay.lv_rect.right - lay.lv_rect.left,
            lay.lv_rect.bottom - lay.lv_rect.top,
        );
        if sync.lv_visible.is_none() {
            show_hwnd(hwnd_lv, list_view_intended_visible);
        }
        if sync.this_pc_visible.is_none() {
            show_hwnd(hwnd_this_pc, this_pc_intended_visible);
        }

        if let Some(ar) = lay.addr_rect {
            pos_show(hwnd_address, ar, true);
        } else {
            show_hwnd(hwnd_address, false);
        }

        if let Some(fr) = lay.filter_rect {
            pos_show(hwnd_filter, fr, false);
        } else {
            show_hwnd(hwnd_filter, false);
        }

        move_hwnd(
            hwnd_overlay_p,
            lay.overlay_primary_rect.left,
            lay.overlay_primary_rect.top,
            lay.overlay_primary_rect.right - lay.overlay_primary_rect.left,
            lay.overlay_primary_rect.bottom - lay.overlay_primary_rect.top,
        );
        move_hwnd(
            hwnd_overlay_s,
            lay.overlay_secondary_rect.left,
            lay.overlay_secondary_rect.top,
            lay.overlay_secondary_rect.right - lay.overlay_secondary_rect.left,
            lay.overlay_secondary_rect.bottom - lay.overlay_secondary_rect.top,
        );

        if !lay.filter_cue.is_empty() {
            let cw: Vec<u16> = lay.filter_cue.encode_utf16().chain(Some(0)).collect();
            unsafe {
                let _ = SendMessageW(
                    hwnd_filter,
                    EM_SETCUEBANNER_MSG,
                    Some(WPARAM(1)),
                    Some(LPARAM(cw.as_ptr() as isize)),
                );
            }
        }

        apply_column_widths(hwnd_lv, &lay.col_widths);

        let new_count = lay.buttons_for_tips.len();
        for (idx, (rect, tip)) in lay.buttons_for_tips.into_iter().enumerate() {
            let mut w: Vec<u16> = tip.encode_utf16().chain(Some(0)).collect();
            let ti = TTTOOLINFOW {
                cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32,
                uFlags: TTF_SUBCLASS,
                hwnd: hwnd_main,
                uId: idx + 1,
                rect,
                lpszText: PWSTR(w.as_mut_ptr()),
                ..Default::default()
            };
            unsafe {
                if idx < old_tip_count {
                    let _ = SendMessageW(
                        hwnd_tooltip,
                        TTM_NEWTOOLRECTW,
                        None,
                        Some(LPARAM(&ti as *const _ as isize)),
                    );
                    let _ = SendMessageW(
                        hwnd_tooltip,
                        TTM_UPDATETIPTEXTW,
                        None,
                        Some(LPARAM(&ti as *const _ as isize)),
                    );
                } else {
                    let _ = SendMessageW(
                        hwnd_tooltip,
                        TTM_ADDTOOLW,
                        None,
                        Some(LPARAM(&ti as *const _ as isize)),
                    );
                }
            }
        }
        for idx in new_count..old_tip_count {
            let ti = TTTOOLINFOW {
                cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32,
                hwnd: hwnd_main,
                uId: idx + 1,
                ..Default::default()
            };
            unsafe {
                let _ = SendMessageW(
                    hwnd_tooltip,
                    TTM_DELTOOLW,
                    None,
                    Some(LPARAM(&ti as *const _ as isize)),
                );
            }
        }
        state.borrow_mut().tooltip_count = new_count;
    }

    if let Some(vis) = sync.lv_visible {
        unsafe {
            let _ = ShowWindow(hwnd_lv, if vis { SW_SHOW } else { SW_HIDE });
        }
    }

    if let Some(vis) = sync.this_pc_visible {
        unsafe {
            let _ = ShowWindow(hwnd_this_pc, if vis { SW_SHOW } else { SW_HIDE });
        }
    }

    if let Some((label, vis)) = sync.overlay_primary {
        let w: Vec<u16> = label.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let _ = SetWindowTextW(hwnd_overlay_p, PCWSTR(w.as_ptr()));
            let _ = ShowWindow(hwnd_overlay_p, if vis { SW_SHOW } else { SW_HIDE });
        }
    }

    if let Some((label, vis)) = sync.overlay_secondary {
        let w: Vec<u16> = label.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let _ = SetWindowTextW(hwnd_overlay_s, PCWSTR(w.as_ptr()));
            let _ = ShowWindow(hwnd_overlay_s, if vis { SW_SHOW } else { SW_HIDE });
        }
    }

    if let Some(lv_sync) = sync.lv_sync {
        if let Some(sort) = lv_sync.sort {
            let active_cols = state.borrow().listview.active_columns.clone();
            apply_sort_header(hwnd_lv, sort, &active_cols);
        }
        apply_virtual_count_and_selection(
            hwnd_lv,
            lv_sync.count,
            lv_sync.invalidate,
            lv_sync.reset_scroll,
            lv_sync.selection.as_ref(),
        );
        state.borrow_mut().listview.suppressing_sel_events = false;
        {
            let mut inner = state.borrow_mut();
            inner.request_visible_thumbnails();
            inner.request_visible_shell_props();
            if inner.sync_scroll_top_pill() {
                sync.repaint_main = true;
            }
        }
    }

    if sync.inline_hide {
        unsafe {
            let _ = ShowWindow(hwnd_inline, SW_HIDE);
        }
    }

    if let Some((rect, initial_text, sel_start, sel_end)) = sync.inline_show {
        let w: Vec<u16> = initial_text.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let _ = SetWindowTextW(hwnd_inline, PCWSTR(w.as_ptr()));
            let _ = SetWindowPos(
                hwnd_inline,
                Some(HWND_TOP),
                rect.left,
                rect.top,
                (rect.right - rect.left).max(16),
                (rect.bottom - rect.top).max(16),
                SWP_SHOWWINDOW,
            );
            let _ = SetFocus(Some(hwnd_inline));
            let _ = SendMessageW(
                hwnd_inline,
                EM_SETSEL_MSG,
                Some(WPARAM(sel_start)),
                Some(LPARAM(sel_end as isize)),
            );
        }
    }

    if let Some(focus_hwnd) = sync.focus_target {
        unsafe {
            let _ = SetFocus(Some(focus_hwnd));
            if focus_hwnd == hwnd_address {
                let _ = SendMessageW(
                    hwnd_address,
                    EM_SETSEL_MSG,
                    Some(WPARAM(0)),
                    Some(LPARAM(-1)),
                );
            }
        }
        if focus_hwnd == hwnd_main {
            announce_focused_chrome_button(state);
        }
    }

    if sync.repaint_main {
        unsafe {
            let _ = InvalidateRect(Some(hwnd_main), None, false);
        }
    } else {
        let mut client = RECT::default();
        let _ = unsafe { GetClientRect(hwnd_main, &mut client) };
        let top_bars = RECT {
            bottom: top_bars_end,
            ..client
        };
        let status_bar = RECT {
            top: status_bar_start,
            ..client
        };
        for (repaint, bar) in [
            (sync.repaint_top_bars, top_bars),
            (sync.repaint_status_bar, status_bar),
        ] {
            if repaint {
                let _ = unsafe { InvalidateRect(Some(hwnd_main), Some(&bar), false) };
            }
        }
    }
    if sync.repaint_lv {
        unsafe {
            let _ = InvalidateRect(Some(hwnd_lv), None, false);
        }
    }
    if sync.repaint_this_pc {
        unsafe {
            let _ = InvalidateRect(Some(hwnd_this_pc), None, false);
        }
    }
    if sync.repaint_tv {
        unsafe {
            let _ = InvalidateRect(Some(hwnd_tv), None, false);
        }
    }
    if sync.repaint_filter {
        unsafe {
            let _ = InvalidateRect(Some(hwnd_filter), None, false);
        }
    }
    if sync.force_update_window {
        unsafe {
            let _ = UpdateWindow(hwnd_lv);
            let _ = UpdateWindow(hwnd_main);
        }
    }
    if let Some(ql) = sync.close_quicklook {
        ql.close();
    }
    if let Some(tw) = sync.close_transfer_win {
        tw.close();
    }
}
