use crate::model::commands::{Command, CommandEligibility};
use crate::model::location::{Location, WidePath};
use crate::model::tab::{SearchBackend, TabState};
use crate::settings::FolderViewMode;
use crate::ui::accessibility::spoken_text;
use crate::ui::dpi::DpiMetrics;
use crate::ui::listview::{format_thousands, format_total_size_human};
use crate::ui::theme::{Palette, ThemeResources};
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    DeleteObject, DrawTextW, FillRect, FrameRect, HDC, HGDIOBJ, RectVisible, RoundRect,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChromeTarget {
    Tab(usize),
    TabClose(usize),
    NewTab,
    TabOverflow,
    NavDrawer,
    NavBack,
    NavForward,
    NavUp,
    NavRefresh,
    BreadcrumbSegment(Location),
    BreadcrumbElided,
    BreadcrumbEmptySpace,
    NarrowSearchToggle,
    FilterSubfolders,
    FilterRegex,
    FilterClear,
    FilterMenu,
    CmdNewFolder,
    CmdCut,
    CmdCopy,
    CmdPaste,
    CmdRename,
    CmdDelete,
    CmdSort,
    CmdView,
    CmdMore,
    CmdUpdate,
    StatusAction,
    ScrollToTop,
    StatusViewDetails,
    StatusViewThumbnails,
}

impl ChromeTarget {
    /// Whether it is drawn in the status bar, and not in the bars above the list.
    pub fn is_in_status_bar(&self) -> bool {
        matches!(
            self,
            Self::StatusAction
                | Self::ScrollToTop
                | Self::StatusViewDetails
                | Self::StatusViewThumbnails
        )
    }
}

#[derive(Clone, Debug)]
pub struct ChromeButton {
    pub target: ChromeTarget,
    pub rect: RECT,
    pub glyph: u16,
    pub label: &'static str,
    pub tooltip: &'static str,
    pub enabled: bool,
    pub accent_glyph: bool,
    pub has_dropdown: bool,
    pub active_badge: bool,
}

/// Formats an accessible name and state summary for a custom-drawn chrome button.
pub fn format_chrome_button_accessible_name(btn: &ChromeButton) -> String {
    // The tooltip says more than the label, such as the shortcut.
    let base = if !btn.tooltip.is_empty() {
        btn.tooltip
    } else if !btn.label.is_empty() {
        btn.label
    } else {
        "Toolbar button"
    };
    spoken_text(&[
        base,
        if btn.active_badge { "active" } else { "" },
        if btn.has_dropdown { "menu" } else { "" },
        if btn.enabled { "" } else { "disabled" },
    ])
}

/// Steps keyboard focus across chrome buttons, preferring enabled buttons while wrapping cleanly.
pub fn next_enabled_chrome_index(
    buttons: &[ChromeButton],
    current: Option<usize>,
    step: isize,
) -> Option<usize> {
    let len = buttons.len();
    if len == 0 {
        return None;
    }
    if step == 0 {
        return buttons.iter().position(|b| b.enabled).or(Some(0));
    }
    let start = current.unwrap_or(0).min(len - 1);
    for offset in 1..=len {
        let idx = if step > 0 {
            (start + offset) % len
        } else {
            (start + len - (offset % len)) % len
        };
        if buttons[idx].enabled {
            return Some(idx);
        }
    }
    Some(if step > 0 {
        (start + 1) % len
    } else if start == 0 {
        len - 1
    } else {
        start - 1
    })
}

#[derive(Clone, Debug)]
pub struct TabSlot {
    pub index: usize,
    pub rect: RECT,
    pub close_rect: RECT,
    pub title: String,
    pub active: bool,
}

#[derive(Clone, Debug)]
pub struct BreadcrumbSlot {
    pub rect: RECT,
    pub label: String,
    pub target: Option<Location>, // None = elided "..." menu
}

#[derive(Clone, Debug, Default)]
pub struct OverflowState {
    pub refresh_in_more: bool,
    pub forward_in_more: bool,
    pub hide_labels: bool,
    pub sort_in_more: bool,
    pub view_in_more: bool,
    pub rename_in_more: bool,
    pub delete_in_more: bool,
    pub cut_in_more: bool,
    pub copy_in_more: bool,
    pub paste_in_more: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ChromeLayout {
    pub tab_slots: Vec<TabSlot>,
    pub new_tab_rect: Option<RECT>,
    pub tab_overflow_rect: Option<RECT>,
    pub buttons: Vec<ChromeButton>,
    pub dividers: Vec<RECT>,
    pub breadcrumb_box: RECT,
    pub breadcrumb_slots: Vec<BreadcrumbSlot>,
    pub breadcrumb_separators: Vec<(RECT, Location)>,
    pub elided_locations: Vec<(String, Location)>,
    pub filter_box: RECT,
    pub filter_edit_rect: RECT,
    pub filter_subfolders_rect: Option<RECT>,
    pub filter_regex_rect: Option<RECT>,
    pub filter_clear_rect: Option<RECT>,
    pub filter_menu_rect: Option<RECT>,
    pub search_subfolders: bool,
    pub search_regex: bool,
    pub filter_error: bool,
    pub address_edit_rect: RECT,
    pub narrow_mode: bool,
    pub narrow_filter_swapped: bool,
    pub overflow: OverflowState,
    pub update_pill_rect: Option<RECT>,
    pub update_pill_label: Option<String>,
    pub status_action_rect: Option<RECT>,
    pub status_action_label: Option<String>,
    pub scroll_top_rect: Option<RECT>,
    pub status_view_details_rect: Option<RECT>,
    pub status_view_thumbs_rect: Option<RECT>,
    pub active_view_mode: FolderViewMode,
    pub drag_indicator_x: Option<i32>,
    pub content_top: i32,
    pub status_top: i32,
}

impl ChromeLayout {
    #[allow(clippy::too_many_arguments)]
    pub fn compute(
        client_w: i32,
        client_h: i32,
        d: &DpiMetrics,
        tabs: &[TabState],
        active_tab: usize,
        elig: &CommandEligibility,
        address_editing: bool,
        narrow_filter_swapped: bool,
        filter_text: &str,
        search_subfolders: bool,
        search_regex: bool,
        filter_error: bool,
        can_everything: bool,
        update_label: Option<&str>,
        view_mode: FolderViewMode,
    ) -> Self {
        let mut lay = Self {
            content_top: d.tab_bar_h + d.nav_bar_h + d.cmd_bar_h + 2,
            status_top: (client_h - d.status_bar_h)
                .max(d.tab_bar_h + d.nav_bar_h + d.cmd_bar_h + 20),
            narrow_filter_swapped,
            search_subfolders,
            search_regex,
            filter_error,
            active_view_mode: view_mode,
            ..Default::default()
        };

        let dip_w = d.dip_width(client_w);
        lay.narrow_mode = dip_w < 760;

        // 1. Tab strip (0 .. tab_bar_h)
        let tab_top = d.scale(5);
        let tab_bot = d.tab_bar_h;
        let plus_w = d.scale(34);
        let overflow_w = d.scale(28);
        let tab_gap = d.scale(4);
        let avail_tab_w = (client_w - d.scale(16) - plus_w - overflow_w).max(d.scale(120));
        let max_tab_w = d.scale(200);
        let min_tab_w = d.scale(108);
        let max_visible = ((avail_tab_w + tab_gap) / (min_tab_w + tab_gap)).max(1) as usize;
        let visible_count = tabs.len().min(max_visible);
        let gaps_total = (visible_count.saturating_sub(1) as i32) * tab_gap;
        let raw_w = if visible_count == 0 {
            max_tab_w
        } else {
            ((avail_tab_w - gaps_total) / visible_count as i32).clamp(min_tab_w, max_tab_w)
        };
        let has_overflow_tabs = visible_count < tabs.len();
        let start_idx = if !has_overflow_tabs || active_tab < visible_count {
            0
        } else {
            (active_tab + 1)
                .saturating_sub(visible_count)
                .min(tabs.len().saturating_sub(visible_count))
        };
        let mut tx = d.scale(8);
        for (i, t) in tabs.iter().enumerate().skip(start_idx).take(visible_count) {
            let r = RECT {
                left: tx,
                top: tab_top,
                right: tx + raw_w,
                bottom: tab_bot,
            };
            let cw = d.scale(24);
            let close_rect = RECT {
                left: r.right - cw - d.scale(4),
                top: tab_top + d.scale(4),
                right: r.right - d.scale(4),
                bottom: tab_bot - d.scale(4),
            };
            lay.tab_slots.push(TabSlot {
                index: i,
                rect: r,
                close_rect,
                title: t.visible_location().title_name(),
                active: i == active_tab,
            });
            tx += raw_w + tab_gap;
        }
        lay.new_tab_rect = Some(RECT {
            left: tx,
            top: tab_top + d.scale(2),
            right: tx + plus_w,
            bottom: tab_bot - d.scale(2),
        });
        if has_overflow_tabs || tabs.len() > 1 {
            let ox = tx + plus_w + d.scale(2);
            if ox + overflow_w <= client_w - d.scale(4) {
                lay.tab_overflow_rect = Some(RECT {
                    left: ox,
                    top: tab_top + d.scale(2),
                    right: ox + overflow_w,
                    bottom: tab_bot - d.scale(2),
                });
            }
        }

        // 2. Navigation bar (tab_bar_h .. tab_bar_h + nav_bar_h)
        let nav_top = d.tab_bar_h;
        let nav_btn_sz = d.btn_h.min(d.nav_bar_h - d.scale(6));
        let nav_btn_y = nav_top + (d.nav_bar_h - nav_btn_sz) / 2;
        let mut nx = d.scale(8);

        if lay.narrow_mode {
            lay.buttons.push(ChromeButton {
                target: ChromeTarget::NavDrawer,
                rect: rect_wh(nx, nav_btn_y, nav_btn_sz, nav_btn_sz),
                glyph: 0xE700,
                label: "",
                tooltip: "Navigation pane (Alt+N)",
                enabled: true,
                accent_glyph: false,
                has_dropdown: false,
                active_badge: false,
            });
            nx += nav_btn_sz + d.scale(4);
        }

        lay.buttons.push(ChromeButton {
            target: ChromeTarget::NavBack,
            rect: rect_wh(nx, nav_btn_y, nav_btn_sz, nav_btn_sz),
            glyph: 0xE72B,
            label: "",
            tooltip: "Back (Alt+Left)",
            enabled: elig.can_back,
            accent_glyph: false,
            has_dropdown: false,
            active_badge: false,
        });
        nx += nav_btn_sz + d.scale(4);

        lay.overflow.forward_in_more = dip_w <= 500;
        lay.overflow.refresh_in_more = dip_w <= 540;

        if !lay.overflow.forward_in_more {
            lay.buttons.push(ChromeButton {
                target: ChromeTarget::NavForward,
                rect: rect_wh(nx, nav_btn_y, nav_btn_sz, nav_btn_sz),
                glyph: 0xE72A,
                label: "",
                tooltip: "Forward (Alt+Right)",
                enabled: elig.can_forward,
                accent_glyph: false,
                has_dropdown: false,
                active_badge: false,
            });
            nx += nav_btn_sz + d.scale(4);
        }

        lay.buttons.push(ChromeButton {
            target: ChromeTarget::NavUp,
            rect: rect_wh(nx, nav_btn_y, nav_btn_sz, nav_btn_sz),
            glyph: 0xE74A,
            label: "",
            tooltip: "Up (Alt+Up)",
            enabled: elig.can_up,
            accent_glyph: false,
            has_dropdown: false,
            active_badge: false,
        });
        nx += nav_btn_sz + d.scale(4);

        if !lay.overflow.refresh_in_more {
            lay.buttons.push(ChromeButton {
                target: ChromeTarget::NavRefresh,
                rect: rect_wh(nx, nav_btn_y, nav_btn_sz, nav_btn_sz),
                glyph: 0xE72C,
                label: "",
                tooltip: "Refresh (F5)",
                enabled: elig.can_refresh,
                accent_glyph: false,
                has_dropdown: false,
                active_badge: false,
            });
            nx += nav_btn_sz + d.scale(6);
        } else {
            nx += d.scale(4);
        }

        let box_h = d.scale(32).max(nav_btn_sz);
        let box_y = nav_top + (d.nav_bar_h - box_h) / 2;
        let pad_r = d.scale(10);

        if !lay.narrow_mode {
            let filter_w = (client_w / 3).clamp(d.scale(260), d.scale(330));
            let f_left = (client_w - pad_r - filter_w).max(nx + d.scale(100));
            lay.filter_box = RECT {
                left: f_left,
                top: box_y,
                right: client_w - pad_r,
                bottom: box_y + box_h,
            };
            lay.breadcrumb_box = RECT {
                left: nx,
                top: box_y,
                right: (f_left - d.scale(10)).max(nx + d.scale(80)),
                bottom: box_y + box_h,
            };
            lay.address_edit_rect = inset_rect(lay.breadcrumb_box, d.scale(6), d.scale(4));
            lay.compute_filter_inner(d, filter_text, can_everything);
        } else if lay.narrow_filter_swapped && !address_editing {
            // Narrow swapped: filter occupies the wide box!
            lay.filter_box = RECT {
                left: nx,
                top: box_y,
                right: (client_w - pad_r).max(nx + d.scale(100)),
                bottom: box_y + box_h,
            };
            lay.breadcrumb_box = RECT::default();
            lay.address_edit_rect = RECT::default();
            lay.compute_filter_inner(d, filter_text, can_everything);
        } else {
            // Narrow normal: breadcrumb + search toggle button
            let search_btn_x = (client_w - pad_r - nav_btn_sz).max(nx + d.scale(60));
            let search_active = !filter_text.is_empty() || search_subfolders || search_regex;
            lay.buttons.push(ChromeButton {
                target: ChromeTarget::NarrowSearchToggle,
                rect: rect_wh(search_btn_x, nav_btn_y, nav_btn_sz, nav_btn_sz),
                glyph: 0xE721,
                label: "",
                tooltip: "Search / filter (Ctrl+F)",
                enabled: true,
                accent_glyph: search_active,
                has_dropdown: false,
                active_badge: search_active,
            });
            lay.breadcrumb_box = RECT {
                left: nx,
                top: box_y,
                right: (search_btn_x - d.scale(6)).max(nx + d.scale(60)),
                bottom: box_y + box_h,
            };
            lay.address_edit_rect = inset_rect(lay.breadcrumb_box, d.scale(6), d.scale(4));
        }

        if !address_editing && lay.breadcrumb_box.right > lay.breadcrumb_box.left {
            let loc = tabs[active_tab].visible_location();
            lay.compute_breadcrumbs(d, loc);
        }

        // 3. Command bar (tab_bar_h + nav_bar_h + 1 .. + cmd_bar_h)
        let cmd_top = d.tab_bar_h + d.nav_bar_h + 1;
        let cmd_btn_h = d.btn_h.min(d.cmd_bar_h - d.scale(6));
        let cmd_btn_y = cmd_top + (d.cmd_bar_h - cmd_btn_h) / 2;

        // Progressive overflow order per SPEC §2:
        // Remove labels before moving Sort, View, Rename, Delete, Cut, Copy, Paste into More.
        lay.overflow.hide_labels = dip_w < 700;
        lay.overflow.sort_in_more = dip_w < 540;
        lay.overflow.view_in_more = dip_w < 500;
        lay.overflow.rename_in_more = dip_w < 460;
        lay.overflow.delete_in_more = dip_w < 430;
        lay.overflow.cut_in_more = dip_w < 400;
        lay.overflow.copy_in_more = dip_w < 370;
        lay.overflow.paste_in_more = dip_w < 340;

        let mut cx = d.scale(10);
        let icon_btn_w = d.scale(38).max(cmd_btn_h);

        // New folder (always kept visible!)
        let nf_w = if lay.overflow.hide_labels {
            icon_btn_w
        } else {
            d.scale(112)
        };
        lay.buttons.push(ChromeButton {
            target: ChromeTarget::CmdNewFolder,
            rect: rect_wh(cx, cmd_btn_y, nf_w, cmd_btn_h),
            glyph: 0xE8F4,
            label: if lay.overflow.hide_labels {
                ""
            } else {
                "New folder"
            },
            tooltip: "New folder (Ctrl+Shift+N)",
            enabled: elig.can_new_folder,
            accent_glyph: elig.can_new_folder,
            has_dropdown: false,
            active_badge: false,
        });
        cx += nf_w + d.scale(6);

        lay.dividers.push(RECT {
            left: cx,
            top: cmd_top + d.scale(10),
            right: cx + 1,
            bottom: cmd_top + d.cmd_bar_h - d.scale(10),
        });
        cx += d.scale(8);

        let mut any_edit_cmd = false;
        if !lay.overflow.cut_in_more {
            lay.buttons.push(ChromeButton {
                target: ChromeTarget::CmdCut,
                rect: rect_wh(cx, cmd_btn_y, icon_btn_w, cmd_btn_h),
                glyph: 0xE8C6,
                label: "",
                tooltip: "Cut (Ctrl+X)",
                enabled: elig.can_cut,
                accent_glyph: false,
                has_dropdown: false,
                active_badge: false,
            });
            cx += icon_btn_w + d.scale(4);
            any_edit_cmd = true;
        }
        if !lay.overflow.copy_in_more {
            lay.buttons.push(ChromeButton {
                target: ChromeTarget::CmdCopy,
                rect: rect_wh(cx, cmd_btn_y, icon_btn_w, cmd_btn_h),
                glyph: 0xE8C8,
                label: "",
                tooltip: "Copy (Ctrl+C)",
                enabled: elig.can_copy,
                accent_glyph: false,
                has_dropdown: false,
                active_badge: false,
            });
            cx += icon_btn_w + d.scale(4);
            any_edit_cmd = true;
        }
        if !lay.overflow.paste_in_more {
            lay.buttons.push(ChromeButton {
                target: ChromeTarget::CmdPaste,
                rect: rect_wh(cx, cmd_btn_y, icon_btn_w, cmd_btn_h),
                glyph: 0xE77F,
                label: "",
                tooltip: "Paste (Ctrl+V)",
                enabled: elig.can_paste,
                accent_glyph: false,
                has_dropdown: false,
                active_badge: false,
            });
            cx += icon_btn_w + d.scale(4);
            any_edit_cmd = true;
        }
        if !lay.overflow.rename_in_more {
            lay.buttons.push(ChromeButton {
                target: ChromeTarget::CmdRename,
                rect: rect_wh(cx, cmd_btn_y, icon_btn_w, cmd_btn_h),
                glyph: 0xE8AC,
                label: "",
                tooltip: "Rename (F2)",
                enabled: elig.can_rename,
                accent_glyph: false,
                has_dropdown: false,
                active_badge: false,
            });
            cx += icon_btn_w + d.scale(4);
            any_edit_cmd = true;
        }
        if !lay.overflow.delete_in_more {
            lay.buttons.push(ChromeButton {
                target: ChromeTarget::CmdDelete,
                rect: rect_wh(cx, cmd_btn_y, icon_btn_w, cmd_btn_h),
                glyph: 0xE74D,
                label: "",
                tooltip: "Delete to Recycle Bin (Delete)",
                enabled: elig.can_delete,
                accent_glyph: false,
                has_dropdown: false,
                active_badge: false,
            });
            cx += icon_btn_w + d.scale(4);
            any_edit_cmd = true;
        }

        if any_edit_cmd && (!lay.overflow.sort_in_more || !lay.overflow.view_in_more) {
            lay.dividers.push(RECT {
                left: cx + d.scale(2),
                top: cmd_top + d.scale(10),
                right: cx + d.scale(3),
                bottom: cmd_top + d.cmd_bar_h - d.scale(10),
            });
            cx += d.scale(10);
        }

        if !lay.overflow.sort_in_more {
            let sw = if lay.overflow.hide_labels {
                icon_btn_w
            } else {
                d.scale(82)
            };
            lay.buttons.push(ChromeButton {
                target: ChromeTarget::CmdSort,
                rect: rect_wh(cx, cmd_btn_y, sw, cmd_btn_h),
                glyph: 0xE8CB,
                label: if lay.overflow.hide_labels { "" } else { "Sort" },
                tooltip: "Sort items",
                enabled: true,
                accent_glyph: false,
                has_dropdown: !lay.overflow.hide_labels,
                active_badge: false,
            });
            cx += sw + d.scale(6);
        }
        if !lay.overflow.view_in_more {
            let vw = if lay.overflow.hide_labels {
                icon_btn_w
            } else {
                d.scale(86)
            };
            lay.buttons.push(ChromeButton {
                target: ChromeTarget::CmdView,
                rect: rect_wh(cx, cmd_btn_y, vw, cmd_btn_h),
                glyph: 0xE8FD,
                label: if lay.overflow.hide_labels { "" } else { "View" },
                tooltip: "View options",
                enabled: true,
                accent_glyph: false,
                has_dropdown: !lay.overflow.hide_labels,
                active_badge: false,
            });
            cx += vw + d.scale(6);
        }

        // More button always visible (clamped inside right edge if very narrow)
        let more_x = cx.min((client_w - icon_btn_w - d.scale(8)).max(d.scale(8)));
        lay.buttons.push(ChromeButton {
            target: ChromeTarget::CmdMore,
            rect: rect_wh(more_x, cmd_btn_y, icon_btn_w, cmd_btn_h),
            glyph: 0xE712,
            label: "",
            tooltip: "More options (Alt+M)",
            enabled: true,
            accent_glyph: false,
            has_dropdown: false,
            active_badge: false,
        });

        if let Some(label) = update_label {
            let pill_w = d.scale((label.chars().count() as i32 * 7 + 34).clamp(96, 176));
            let pill_right = client_w - d.scale(10);
            let pill_left = pill_right - pill_w;
            if pill_left >= more_x + icon_btn_w + d.scale(10) {
                lay.update_pill_rect = Some(RECT {
                    left: pill_left,
                    top: cmd_btn_y + d.scale(2),
                    right: pill_right,
                    bottom: cmd_btn_y + cmd_btn_h - d.scale(2),
                });
                lay.update_pill_label = Some(label.to_string());
            }
        }

        let btn_w = d.scale(26);
        let st_top = lay.status_top + d.scale(2);
        let st_bot = (lay.status_top + d.status_bar_h - d.scale(2)).max(st_top + d.scale(14));
        let thumbs_right = client_w - d.scale(8);
        let thumbs_left = thumbs_right - btn_w;
        let details_right = thumbs_left - d.scale(2);
        let details_left = details_right - btn_w;
        if details_left >= d.scale(140) {
            lay.status_view_thumbs_rect = Some(RECT {
                left: thumbs_left,
                top: st_top,
                right: thumbs_right,
                bottom: st_bot,
            });
            lay.status_view_details_rect = Some(RECT {
                left: details_left,
                top: st_top,
                right: details_right,
                bottom: st_bot,
            });
        }

        lay
    }

    fn compute_filter_inner(&mut self, d: &DpiMetrics, filter_text: &str, _can_everything: bool) {
        let fb = self.filter_box;
        if fb.right <= fb.left {
            return;
        }
        let icon_w = d.scale(26);
        let menu_w = d.scale(22);
        let clear_w = if filter_text.is_empty() {
            0
        } else {
            d.scale(20)
        };
        let toggle_w = d.scale(24);
        let toggle_gap = d.scale(2);
        let pad_v = d.scale(3).max(2);

        let mut right_edge = fb.right - 1;
        self.filter_menu_rect = Some(RECT {
            left: right_edge - menu_w,
            top: fb.top + 1,
            right: right_edge,
            bottom: fb.bottom - 1,
        });
        right_edge -= menu_w;

        if clear_w > 0 {
            self.filter_clear_rect = Some(RECT {
                left: right_edge - clear_w,
                top: fb.top + 1,
                right: right_edge,
                bottom: fb.bottom - 1,
            });
            right_edge -= clear_w;
        }

        // Only place inline mode toggles if there is enough room for the text input
        let min_edit_w = d.scale(72);
        if right_edge - (toggle_w * 2 + toggle_gap * 2) >= fb.left + icon_w + min_edit_w {
            right_edge -= toggle_gap;
            self.filter_regex_rect = Some(RECT {
                left: right_edge - toggle_w,
                top: fb.top + pad_v,
                right: right_edge,
                bottom: fb.bottom - pad_v,
            });
            right_edge -= toggle_w + toggle_gap;
            self.filter_subfolders_rect = Some(RECT {
                left: right_edge - toggle_w,
                top: fb.top + pad_v,
                right: right_edge,
                bottom: fb.bottom - pad_v,
            });
            right_edge -= toggle_w;
        }

        self.filter_edit_rect = RECT {
            left: fb.left + icon_w + d.scale(4),
            top: fb.top + d.scale(5),
            right: (right_edge - d.scale(3)).max(fb.left + icon_w + d.scale(16)),
            bottom: fb.bottom - d.scale(4),
        };
    }

    fn compute_breadcrumbs(&mut self, d: &DpiMetrics, loc: &Location) {
        let bb = self.breadcrumb_box;
        let icon_pad = d.scale(30);
        let avail_w = (bb.right - bb.left - icon_pad - d.scale(12)).max(d.scale(40));

        let mut full_segs: Vec<(String, Location)> = Vec::new();
        if matches!(loc, Location::RecycleBin) {
            full_segs.push(("Recycle Bin".to_string(), Location::RecycleBin));
        } else {
            full_segs.push(("This PC".to_string(), Location::ThisPc));
            match loc {
                Location::FsPath(wp) => {
                    for (label, path) in wp.segments() {
                        full_segs.push((label, Location::FsPath(path)));
                    }
                }
                Location::Archive { archive, inner } => {
                    let segs = archive.segments();
                    if let Some((last, parents)) = segs.split_last() {
                        for (label, path) in parents {
                            full_segs.push((label.clone(), Location::FsPath(path.clone())));
                        }
                        full_segs.push((
                            last.0.clone(),
                            Location::Archive {
                                archive: archive.clone(),
                                inner: String::new(),
                            },
                        ));
                    }
                    let mut prefix = String::new();
                    for part in crate::fs::archive::normalize_inner_dir(inner)
                        .split('/')
                        .filter(|s| !s.is_empty())
                    {
                        if !prefix.is_empty() {
                            prefix.push('/');
                        }
                        prefix.push_str(part);
                        full_segs.push((
                            part.to_string(),
                            Location::Archive {
                                archive: archive.clone(),
                                inner: prefix.clone(),
                            },
                        ));
                    }
                }
                Location::ThisPc | Location::RecycleBin => {}
            }
        }

        // Estimate segment widths; elide middle ancestors first (keeping root/This PC? Wait:
        // in states.png narrow view, it shows `… › Projects › Archive`! So keep last 2 and elide earlier ones if needed!)
        let est_w =
            |s: &str| -> i32 { d.scale((s.chars().count() as i32 * 8).clamp(24, 180) + 18) };
        let sep_w = d.scale(14);

        let total_est: i32 = full_segs.iter().map(|(l, _)| est_w(l) + sep_w).sum();
        let mut display_segs: Vec<(String, Option<Location>)> = Vec::new();

        if total_est <= avail_w || full_segs.len() <= 2 {
            for (l, loc) in full_segs {
                display_segs.push((l, Some(loc)));
            }
        } else {
            // Elide from the front/middle while keeping at least the last 2 (or 1 if very narrow)
            let mut keep_tail = 2.min(full_segs.len());
            let mut used = d.scale(28); // "…"
            for (l, _) in &full_segs[full_segs.len() - keep_tail..] {
                used += est_w(l) + sep_w;
            }
            if used > avail_w && keep_tail > 1 {
                keep_tail = 1;
            }
            let elide_end = full_segs.len().saturating_sub(keep_tail);
            if elide_end > 0 {
                self.elided_locations = full_segs[..elide_end].to_vec();
                display_segs.push(("…".to_string(), None));
            }
            for (l, loc) in full_segs[elide_end..].iter().cloned() {
                display_segs.push((l, Some(loc)));
            }
        }

        let mut x = bb.left + icon_pad;
        let max_x = bb.right - d.scale(6);
        let seg_count = display_segs.len();
        for (idx, (label, target)) in display_segs.into_iter().enumerate() {
            if x >= max_x {
                break;
            }
            let w = est_w(&label).min(max_x - x);
            let seg_rect = RECT {
                left: x,
                top: bb.top + d.scale(3),
                right: x + w,
                bottom: bb.bottom - d.scale(3),
            };
            if idx + 1 < seg_count
                && let Some(ref loc) = target
            {
                let sep_rect = RECT {
                    left: seg_rect.right,
                    top: bb.top + d.scale(3),
                    right: (seg_rect.right + sep_w).min(bb.right - d.scale(2)),
                    bottom: bb.bottom - d.scale(3),
                };
                if sep_rect.right > sep_rect.left {
                    self.breadcrumb_separators.push((sep_rect, loc.clone()));
                }
            }
            self.breadcrumb_slots.push(BreadcrumbSlot {
                rect: seg_rect,
                label,
                target,
            });
            x += w;
            if idx + 1 < seg_count {
                x += sep_w;
            }
        }
    }

    pub fn set_scroll_top(&mut self, client_w: i32, d: &DpiMetrics, visible: bool) {
        if visible {
            let pill_w = d.scale(62);
            let pill_right = if let Some(ref dr) = self.status_view_details_rect {
                dr.left - d.scale(8)
            } else {
                client_w - d.scale(48)
            };
            let pill_left = pill_right - pill_w;
            if pill_left >= d.scale(140) {
                let top = self.status_top + d.scale(3);
                let bottom = (self.status_top + d.status_bar_h - d.scale(3)).max(top + d.scale(14));
                self.scroll_top_rect = Some(RECT {
                    left: pill_left,
                    top,
                    right: pill_right,
                    bottom,
                });
                return;
            }
        }
        self.scroll_top_rect = None;
    }

    pub fn set_status_action(&mut self, client_w: i32, d: &DpiMetrics, label: Option<&str>) {
        if let Some(lbl) = label.map(str::trim).filter(|s| !s.is_empty()) {
            let pill_w = d.scale((lbl.chars().count() as i32 * 7 + 26).clamp(72, 180));
            let pill_right = if let Some(ref st) = self.scroll_top_rect {
                st.left - d.scale(6)
            } else if let Some(ref dr) = self.status_view_details_rect {
                dr.left - d.scale(8)
            } else {
                client_w - d.scale(48)
            };
            let pill_left = pill_right - pill_w;
            if pill_left >= d.scale(140) {
                let top = self.status_top + d.scale(3);
                let bottom = (self.status_top + d.status_bar_h - d.scale(3)).max(top + d.scale(14));
                self.status_action_rect = Some(RECT {
                    left: pill_left,
                    top,
                    right: pill_right,
                    bottom,
                });
                self.status_action_label = Some(lbl.to_string());
                return;
            }
        }
        self.status_action_rect = None;
        self.status_action_label = None;
    }

    pub fn set_drag_indicator(&mut self, x: Option<i32>) {
        self.drag_indicator_x = x;
    }

    pub fn tab_drop_index(&self, x: i32) -> Option<usize> {
        if self.tab_slots.is_empty() {
            return None;
        }
        for slot in &self.tab_slots {
            let mid = (slot.rect.left + slot.rect.right) / 2;
            if x < mid {
                return Some(slot.index);
            }
        }
        self.tab_slots.last().map(|s| s.index + 1)
    }

    pub fn tab_drop_indicator_x(&self, drop_index: usize) -> Option<i32> {
        if self.tab_slots.is_empty() {
            return None;
        }
        if drop_index == 0 {
            return Some(self.tab_slots[0].rect.left);
        }
        if let Some(pos) = self.tab_slots.iter().position(|s| s.index == drop_index) {
            let curr = &self.tab_slots[pos];
            // The first visible tab of a scrolled strip has no tab to its left.
            let Some(prev) = pos.checked_sub(1).map(|p| &self.tab_slots[p]) else {
                return Some(curr.rect.left);
            };
            return Some((prev.rect.right + curr.rect.left) / 2);
        }
        self.tab_slots.last().map(|s| s.rect.right + 2)
    }

    pub fn hit_test_tab(&self, x: i32, y: i32) -> Option<usize> {
        self.tab_slots
            .iter()
            .find(|t| pt_in_rect(x, y, &t.rect))
            .map(|t| t.index)
    }

    pub fn hit_test_breadcrumb(&self, x: i32, y: i32) -> Option<(RECT, Location)> {
        if !pt_in_rect(x, y, &self.breadcrumb_box) {
            return None;
        }
        for seg in &self.breadcrumb_slots {
            if pt_in_rect(x, y, &seg.rect)
                && let Some(ref loc) = seg.target
            {
                return Some((seg.rect, loc.clone()));
            }
        }
        None
    }

    pub fn hit_test_breadcrumb_separator(&self, x: i32, y: i32) -> Option<(RECT, Location)> {
        if !pt_in_rect(x, y, &self.breadcrumb_box) {
            return None;
        }
        for (rc, loc) in &self.breadcrumb_separators {
            if pt_in_rect(x, y, rc) {
                return Some((*rc, loc.clone()));
            }
        }
        None
    }

    pub fn hit_test(&self, x: i32, y: i32) -> Option<ChromeTarget> {
        for t in &self.tab_slots {
            if pt_in_rect(x, y, &t.close_rect) {
                return Some(ChromeTarget::TabClose(t.index));
            }
            if pt_in_rect(x, y, &t.rect) {
                return Some(ChromeTarget::Tab(t.index));
            }
        }
        if let Some(ref r) = self.new_tab_rect
            && pt_in_rect(x, y, r)
        {
            return Some(ChromeTarget::NewTab);
        }
        if let Some(ref r) = self.tab_overflow_rect
            && pt_in_rect(x, y, r)
        {
            return Some(ChromeTarget::TabOverflow);
        }
        for b in &self.buttons {
            if pt_in_rect(x, y, &b.rect) {
                return Some(b.target.clone());
            }
        }
        if let Some(ref ur) = self.update_pill_rect
            && pt_in_rect(x, y, ur)
        {
            return Some(ChromeTarget::CmdUpdate);
        }
        if let Some(ref sr) = self.status_action_rect
            && pt_in_rect(x, y, sr)
        {
            return Some(ChromeTarget::StatusAction);
        }
        if let Some(ref st) = self.scroll_top_rect
            && pt_in_rect(x, y, st)
        {
            return Some(ChromeTarget::ScrollToTop);
        }
        if let Some(ref dr) = self.status_view_details_rect
            && pt_in_rect(x, y, dr)
        {
            return Some(ChromeTarget::StatusViewDetails);
        }
        if let Some(ref tr) = self.status_view_thumbs_rect
            && pt_in_rect(x, y, tr)
        {
            return Some(ChromeTarget::StatusViewThumbnails);
        }
        if let Some(ref r) = self.filter_subfolders_rect
            && pt_in_rect(x, y, r)
        {
            return Some(ChromeTarget::FilterSubfolders);
        }
        if let Some(ref r) = self.filter_regex_rect
            && pt_in_rect(x, y, r)
        {
            return Some(ChromeTarget::FilterRegex);
        }
        if let Some(ref r) = self.filter_clear_rect
            && pt_in_rect(x, y, r)
        {
            return Some(ChromeTarget::FilterClear);
        }
        if let Some(ref r) = self.filter_menu_rect
            && pt_in_rect(x, y, r)
        {
            return Some(ChromeTarget::FilterMenu);
        }
        if pt_in_rect(x, y, &self.breadcrumb_box) {
            for seg in &self.breadcrumb_slots {
                if pt_in_rect(x, y, &seg.rect) {
                    return match &seg.target {
                        Some(loc) => Some(ChromeTarget::BreadcrumbSegment(loc.clone())),
                        None => Some(ChromeTarget::BreadcrumbElided),
                    };
                }
            }
            return Some(ChromeTarget::BreadcrumbEmptySpace);
        }
        None
    }

    pub fn target_command(target: &ChromeTarget) -> Option<Command> {
        match target {
            ChromeTarget::NewTab => Some(Command::NewTab),
            ChromeTarget::NavDrawer => Some(Command::ToggleDrawerOrTree),
            ChromeTarget::NavBack => Some(Command::Back),
            ChromeTarget::NavForward => Some(Command::Forward),
            ChromeTarget::NavUp => Some(Command::Up),
            ChromeTarget::NavRefresh => Some(Command::Refresh),
            ChromeTarget::FilterSubfolders => Some(Command::ToggleSearchSubfolders),
            ChromeTarget::FilterRegex => Some(Command::ToggleSearchRegex),
            ChromeTarget::FilterClear => Some(Command::ClearFilter),
            ChromeTarget::FilterMenu => Some(Command::OpenFilterMenu),
            ChromeTarget::CmdNewFolder => Some(Command::NewFolder),
            ChromeTarget::CmdCut => Some(Command::Cut),
            ChromeTarget::CmdCopy => Some(Command::Copy),
            ChromeTarget::CmdPaste => Some(Command::Paste),
            ChromeTarget::CmdRename => Some(Command::Rename),
            ChromeTarget::CmdDelete => Some(Command::DeleteRecycle),
            ChromeTarget::CmdSort => Some(Command::OpenSortMenu),
            ChromeTarget::CmdView => Some(Command::OpenViewMenu),
            ChromeTarget::CmdMore => Some(Command::OpenMoreMenu),
            ChromeTarget::CmdUpdate => Some(Command::InstallUpdate),
            ChromeTarget::ScrollToTop => Some(Command::ScrollToTop),
            ChromeTarget::StatusViewDetails => {
                Some(Command::SetFolderView(FolderViewMode::Detailed))
            }
            ChromeTarget::StatusViewThumbnails => {
                Some(Command::SetFolderView(FolderViewMode::Thumbnails))
            }
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[allow(dead_code)]
    pub fn paint(
        &self,
        hdc: HDC,
        client_w: i32,
        client_h: i32,
        d: &DpiMetrics,
        theme: &ThemeResources,
        tab: &TabState,
        address_editing: bool,
        filter_text: &str,
        hover_target: Option<&ChromeTarget>,
        status_notice: Option<&str>,
    ) {
        self.paint_with_status(
            hdc,
            client_w,
            client_h,
            d,
            theme,
            tab,
            address_editing,
            filter_text,
            hover_target,
            StatusBarContext {
                notice: status_notice,
                drive_free_bytes: None,
                hidden_shown: false,
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn paint_with_status(
        &self,
        hdc: HDC,
        client_w: i32,
        client_h: i32,
        d: &DpiMetrics,
        theme: &ThemeResources,
        tab: &TabState,
        address_editing: bool,
        filter_text: &str,
        hover_target: Option<&ChromeTarget>,
        status_ctx: StatusBarContext<'_>,
    ) {
        let p = &theme.palette;
        unsafe {
            SetBkMode(hdc, TRANSPARENT);

            // 1. Tab strip background
            let tab_bg = RECT {
                left: 0,
                top: 0,
                right: client_w,
                bottom: d.tab_bar_h,
            };
            FillRect(hdc, &tab_bg, theme.brush_bar);

            for slot in &self.tab_slots {
                // In a contrast theme the tab strip and the page have the same colour.
                let highlighted = slot.active && p.is_high_contrast();
                let ink = |normal| ink_on(p, highlighted, normal);
                if highlighted {
                    FillRect(hdc, &slot.rect, theme.brush_active);
                } else if slot.active {
                    FillRect(hdc, &slot.rect, theme.brush_page);
                } else if hover_target == Some(&ChromeTarget::Tab(slot.index)) {
                    mark_hover(hdc, &slot.rect, theme);
                }
                // Folder glyph
                let folder_rc = RECT {
                    left: slot.rect.left + d.scale(10),
                    top: slot.rect.top,
                    right: slot.rect.left + d.scale(28),
                    bottom: slot.rect.bottom,
                };
                draw_glyph(hdc, theme.font_icon, 0xE8B7, &folder_rc, ink(p.folder_top));

                // Title
                SelectObject(
                    hdc,
                    HGDIOBJ(if slot.active {
                        theme.font_semibold.0
                    } else {
                        theme.font_body.0
                    }),
                );
                SetTextColor(hdc, ink(p.text));
                let mut trc = RECT {
                    left: slot.rect.left + d.scale(32),
                    top: slot.rect.top,
                    right: slot.close_rect.left - d.scale(4),
                    bottom: slot.rect.bottom,
                };
                let mut tw: Vec<u16> = slot.title.encode_utf16().collect();
                DrawTextW(
                    hdc,
                    &mut tw,
                    &mut trc,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                );

                // Close x
                let close_hovered = hover_target == Some(&ChromeTarget::TabClose(slot.index));
                draw_glyph(
                    hdc,
                    theme.font_icon_sm,
                    0xE711,
                    &slot.close_rect,
                    ink(if close_hovered { p.text } else { p.secondary }),
                );
                if close_hovered && p.is_high_contrast() {
                    let brush = if highlighted {
                        theme.brush_focus_on_highlight
                    } else {
                        theme.brush_focus
                    };
                    FrameRect(hdc, &slot.close_rect, brush);
                }
            }

            if let Some(ref nr) = self.new_tab_rect {
                let hovered = hover_target == Some(&ChromeTarget::NewTab);
                if hovered {
                    FillRect(hdc, nr, theme.brush_sel);
                }
                draw_glyph(hdc, theme.font_icon, 0xE710, nr, ink_on(p, hovered, p.text));
            }
            if let Some(ref or) = self.tab_overflow_rect {
                let hovered = hover_target == Some(&ChromeTarget::TabOverflow);
                if hovered {
                    FillRect(hdc, or, theme.brush_sel);
                }
                let fg = ink_on(p, hovered, p.secondary);
                draw_glyph(hdc, theme.font_icon_sm, 0xE70D, or, fg);
            }
            if let Some(dx) = self.drag_indicator_x {
                let line_w = d.scale(3).max(2);
                let left = (dx - line_w / 2).max(0);
                let ind_rc = RECT {
                    left,
                    top: d.scale(4),
                    right: (left + line_w).min(client_w),
                    bottom: d.tab_bar_h - d.scale(2),
                };
                FillRect(hdc, &ind_rc, theme.brush_focus);
            }

            // 2. Nav bar + Command bar backgrounds (connected to active tab: `page` fill)
            let nav_and_cmd = RECT {
                left: 0,
                top: d.tab_bar_h,
                right: client_w,
                bottom: self.content_top,
            };
            FillRect(hdc, &nav_and_cmd, theme.brush_page);

            let div_nav = RECT {
                left: 0,
                top: d.tab_bar_h + d.nav_bar_h,
                right: client_w,
                bottom: d.tab_bar_h + d.nav_bar_h + 1,
            };
            FillRect(hdc, &div_nav, theme.brush_divider);

            let div_cmd = RECT {
                left: 0,
                top: self.content_top - 1,
                right: client_w,
                bottom: self.content_top,
            };
            FillRect(hdc, &div_cmd, theme.brush_divider);

            for dr in &self.dividers {
                FillRect(hdc, dr, theme.brush_divider);
            }

            // 3. Breadcrumb box
            if !address_editing && self.breadcrumb_box.right > self.breadcrumb_box.left {
                let b_brush = if self.narrow_mode {
                    theme.brush_bar
                } else {
                    theme.brush_input
                };
                FillRect(hdc, &self.breadcrumb_box, b_brush);
                FrameRect(hdc, &self.breadcrumb_box, theme.brush_divider);

                if !self.narrow_mode {
                    let ico_rc = RECT {
                        left: self.breadcrumb_box.left + d.scale(6),
                        top: self.breadcrumb_box.top,
                        right: self.breadcrumb_box.left + d.scale(28),
                        bottom: self.breadcrumb_box.bottom,
                    };
                    let glyph = match tab.visible_location() {
                        Location::ThisPc => 0xE7F8,
                        Location::RecycleBin => 0xE74D,
                        Location::FsPath(_) => 0xE770,
                        Location::Archive { .. } => 0xE7B8,
                    };
                    draw_glyph(hdc, theme.font_icon, glyph, &ico_rc, p.focus);
                }

                SelectObject(hdc, HGDIOBJ(theme.font_body.0));
                for (idx, seg) in self.breadcrumb_slots.iter().enumerate() {
                    let hovered = match (hover_target, &seg.target) {
                        (Some(ChromeTarget::BreadcrumbSegment(at)), Some(l)) => at == l,
                        (Some(ChromeTarget::BreadcrumbElided), None) => true,
                        _ => false,
                    };
                    if hovered {
                        FillRect(hdc, &seg.rect, theme.brush_sel);
                    }
                    SetTextColor(hdc, ink_on(p, hovered, p.text));
                    let mut r = seg.rect;
                    let mut w: Vec<u16> = seg.label.encode_utf16().collect();
                    DrawTextW(
                        hdc,
                        &mut w,
                        &mut r,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                    );
                    if idx + 1 < self.breadcrumb_slots.len() {
                        let sep_rc = RECT {
                            left: seg.rect.right,
                            top: self.breadcrumb_box.top,
                            right: seg.rect.right + d.scale(14),
                            bottom: self.breadcrumb_box.bottom,
                        };
                        SetTextColor(hdc, p.secondary);
                        let mut sep_w: Vec<u16> = "›".encode_utf16().collect();
                        let mut sr = sep_rc;
                        DrawTextW(
                            hdc,
                            &mut sep_w,
                            &mut sr,
                            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                        );
                    }
                }
            }

            // 4. Filter box
            if self.filter_box.right > self.filter_box.left {
                FillRect(hdc, &self.filter_box, theme.brush_input);
                if self.filter_error {
                    let danger_brush = CreateSolidBrush(p.danger);
                    FrameRect(hdc, &self.filter_box, danger_brush);
                    let _ = DeleteObject(HGDIOBJ(danger_brush.0));
                } else {
                    let border_brush = if !filter_text.is_empty()
                        || self.narrow_filter_swapped
                        || self.search_subfolders
                        || self.search_regex
                    {
                        theme.brush_focus
                    } else {
                        theme.brush_divider
                    };
                    FrameRect(hdc, &self.filter_box, border_brush);
                }

                let mag_rc = RECT {
                    left: self.filter_box.left + d.scale(6),
                    top: self.filter_box.top,
                    right: self.filter_box.left + d.scale(26),
                    bottom: self.filter_box.bottom,
                };
                draw_glyph(
                    hdc,
                    theme.font_icon,
                    0xE721,
                    &mag_rc,
                    if self.filter_error {
                        p.danger
                    } else if filter_text.is_empty()
                        && !self.search_subfolders
                        && !self.search_regex
                    {
                        p.secondary
                    } else {
                        p.focus
                    },
                );

                if let Some(ref sr) = self.filter_subfolders_rect {
                    if self.search_subfolders {
                        FillRect(hdc, sr, theme.brush_active);
                        FrameRect(hdc, sr, theme.brush_focus);
                    } else if hover_target == Some(&ChromeTarget::FilterSubfolders) {
                        mark_hover(hdc, sr, theme);
                    }
                    draw_glyph(
                        hdc,
                        theme.font_icon_sm,
                        0xE8B7,
                        sr,
                        if self.search_subfolders {
                            p.on_highlight(p.focus)
                        } else {
                            p.secondary
                        },
                    );
                }

                if let Some(ref rr) = self.filter_regex_rect {
                    if self.search_regex {
                        FillRect(hdc, rr, theme.brush_active);
                        FrameRect(hdc, rr, theme.brush_focus);
                    } else if hover_target == Some(&ChromeTarget::FilterRegex) {
                        mark_hover(hdc, rr, theme);
                    }
                    SelectObject(
                        hdc,
                        HGDIOBJ(if self.search_regex {
                            theme.font_semibold.0
                        } else {
                            theme.font_secondary.0
                        }),
                    );
                    SetTextColor(
                        hdc,
                        if tab.search_error_is_regex {
                            ink_on(p, self.search_regex, p.danger)
                        } else if self.search_regex {
                            p.on_highlight(p.focus)
                        } else {
                            p.secondary
                        },
                    );
                    let mut r = *rr;
                    let mut txt: Vec<u16> = ".*".encode_utf16().collect();
                    DrawTextW(
                        hdc,
                        &mut txt,
                        &mut r,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                    );
                }

                if let Some(ref cr) = self.filter_clear_rect {
                    let hovered = hover_target == Some(&ChromeTarget::FilterClear);
                    if hovered {
                        FillRect(hdc, cr, theme.brush_sel);
                    }
                    let fg = ink_on(p, hovered, p.text);
                    draw_glyph(hdc, theme.font_icon_sm, 0xE711, cr, fg);
                }
                if let Some(ref mr) = self.filter_menu_rect {
                    let hovered = hover_target == Some(&ChromeTarget::FilterMenu);
                    if hovered {
                        FillRect(hdc, mr, theme.brush_sel);
                    }
                    let fg = ink_on(p, hovered, p.secondary);
                    draw_glyph(hdc, theme.font_icon_sm, 0xE70D, mr, fg);
                }
            }

            // 5. Chrome buttons
            for b in &self.buttons {
                let hovered = hover_target == Some(&b.target) && b.enabled;
                if hovered {
                    FillRect(hdc, &b.rect, theme.brush_sel);
                }
                let fg = if !b.enabled {
                    p.disabled
                } else {
                    ink_on(p, hovered, if b.accent_glyph { p.focus } else { p.text })
                };

                if b.label.is_empty() {
                    draw_glyph(hdc, theme.font_icon, b.glyph, &b.rect, fg);
                    if b.active_badge {
                        let dot = RECT {
                            left: b.rect.right - d.scale(8),
                            top: b.rect.top + d.scale(5),
                            right: b.rect.right - d.scale(3),
                            bottom: b.rect.top + d.scale(10),
                        };
                        let brush = if hovered {
                            theme.brush_focus_on_highlight
                        } else {
                            theme.brush_focus
                        };
                        FillRect(hdc, &dot, brush);
                    }
                } else {
                    let ico_rc = RECT {
                        left: b.rect.left + d.scale(6),
                        top: b.rect.top,
                        right: b.rect.left + d.scale(26),
                        bottom: b.rect.bottom,
                    };
                    draw_glyph(hdc, theme.font_icon, b.glyph, &ico_rc, fg);

                    SelectObject(hdc, HGDIOBJ(theme.font_body.0));
                    SetTextColor(hdc, fg);
                    let mut trc = RECT {
                        left: b.rect.left + d.scale(28),
                        top: b.rect.top,
                        right: b.rect.right
                            - if b.has_dropdown {
                                d.scale(18)
                            } else {
                                d.scale(4)
                            },
                        bottom: b.rect.bottom,
                    };
                    let mut lw: Vec<u16> = b.label.encode_utf16().collect();
                    DrawTextW(hdc, &mut lw, &mut trc, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

                    if b.has_dropdown {
                        let dr_rc = RECT {
                            left: b.rect.right - d.scale(18),
                            top: b.rect.top,
                            right: b.rect.right - d.scale(4),
                            bottom: b.rect.bottom,
                        };
                        let fg = ink_on(p, hovered, p.secondary);
                        draw_glyph(hdc, theme.font_icon_sm, 0xE70D, &dr_rc, fg);
                    }
                }
            }

            if let (Some(ur), Some(label)) = (&self.update_pill_rect, &self.update_pill_label) {
                let hovered = hover_target == Some(&ChromeTarget::CmdUpdate);
                let bg_brush = if hovered {
                    theme.brush_update_hover
                } else {
                    theme.brush_update_bg
                };
                let old_brush = SelectObject(hdc, HGDIOBJ(bg_brush.0));
                let old_pen = SelectObject(hdc, HGDIOBJ(theme.pen_update_border.0));
                let rad = d.scale(5);
                let _ = RoundRect(hdc, ur.left, ur.top, ur.right, ur.bottom, rad, rad);
                let _ = SelectObject(hdc, old_brush);
                let _ = SelectObject(hdc, old_pen);

                let ico_rc = RECT {
                    left: ur.left + d.scale(6),
                    top: ur.top,
                    right: ur.left + d.scale(22),
                    bottom: ur.bottom,
                };
                draw_glyph(
                    hdc,
                    theme.font_icon_sm,
                    0xE896,
                    &ico_rc,
                    ink_on(p, hovered, p.focus),
                );

                SelectObject(hdc, HGDIOBJ(theme.font_semibold.0));
                SetTextColor(hdc, ink_on(p, hovered, p.text));
                let mut trc = RECT {
                    left: ur.left + d.scale(24),
                    top: ur.top,
                    right: ur.right - d.scale(6),
                    bottom: ur.bottom,
                };
                let mut lw: Vec<u16> = label.encode_utf16().collect();
                DrawTextW(
                    hdc,
                    &mut lw,
                    &mut trc,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                );
            }

            // 6. Status bar
            let div_status = RECT {
                left: 0,
                top: self.status_top - 1,
                right: client_w,
                bottom: self.status_top,
            };
            let st_bg = RECT {
                left: 0,
                top: self.status_top,
                right: client_w,
                bottom: client_h,
            };
            // Adding up a large selection takes a while, so not for a repaint of the other bars.
            if !RectVisible(hdc, &div_status).as_bool() && !RectVisible(hdc, &st_bg).as_bool() {
                return;
            }
            FillRect(hdc, &div_status, theme.brush_divider);
            FillRect(hdc, &st_bg, theme.brush_bar);

            let mut status_text = format_status_bar_with_context(
                tab,
                status_ctx.drive_free_bytes,
                status_ctx.hidden_shown,
            );
            if let Some(notice) = status_ctx.notice
                && !notice.is_empty()
            {
                status_text.push_str("   |   ");
                status_text.push_str(notice);
            }
            let mut status_right = if let Some(ref dr) = self.status_view_details_rect {
                dr.left - d.scale(8)
            } else {
                client_w - d.scale(48)
            };
            if let Some(ref sr) = self.status_action_rect {
                status_right = status_right.min(sr.left - d.scale(10));
            }
            if let Some(ref st) = self.scroll_top_rect {
                status_right = status_right.min(st.left - d.scale(10));
            }
            SelectObject(hdc, HGDIOBJ(theme.font_secondary.0));
            SetTextColor(hdc, p.secondary);
            let mut strc = RECT {
                left: d.scale(16),
                top: self.status_top,
                right: status_right.max(d.scale(16)),
                bottom: client_h,
            };
            let mut stw: Vec<u16> = status_text.encode_utf16().collect();
            DrawTextW(
                hdc,
                &mut stw,
                &mut strc,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );

            if let (Some(sr), Some(label)) = (&self.status_action_rect, &self.status_action_label) {
                let hovered = hover_target == Some(&ChromeTarget::StatusAction);
                let bg_brush = if hovered {
                    theme.brush_update_hover
                } else {
                    theme.brush_update_bg
                };
                let old_brush = SelectObject(hdc, HGDIOBJ(bg_brush.0));
                let old_pen = SelectObject(hdc, HGDIOBJ(theme.pen_update_border.0));
                let rad = d.scale(5);
                let _ = RoundRect(hdc, sr.left, sr.top, sr.right, sr.bottom, rad, rad);
                let _ = SelectObject(hdc, old_brush);
                let _ = SelectObject(hdc, old_pen);

                SelectObject(hdc, HGDIOBJ(theme.font_semibold.0));
                SetTextColor(hdc, ink_on(p, hovered, p.text));
                let mut trc = RECT {
                    left: sr.left + d.scale(8),
                    top: sr.top,
                    right: sr.right - d.scale(8),
                    bottom: sr.bottom,
                };
                let mut lw: Vec<u16> = label.encode_utf16().collect();
                DrawTextW(
                    hdc,
                    &mut lw,
                    &mut trc,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
            }

            if let Some(ref st) = self.scroll_top_rect {
                let hovered = hover_target == Some(&ChromeTarget::ScrollToTop);
                let bg_brush = if hovered {
                    theme.brush_update_hover
                } else {
                    theme.brush_update_bg
                };
                let old_brush = SelectObject(hdc, HGDIOBJ(bg_brush.0));
                let old_pen = SelectObject(hdc, HGDIOBJ(theme.pen_update_border.0));
                let rad = d.scale(5);
                let _ = RoundRect(hdc, st.left, st.top, st.right, st.bottom, rad, rad);
                let _ = SelectObject(hdc, old_brush);
                let _ = SelectObject(hdc, old_pen);

                let ico_rc = RECT {
                    left: st.left + d.scale(6),
                    top: st.top,
                    right: st.left + d.scale(22),
                    bottom: st.bottom,
                };
                draw_glyph(
                    hdc,
                    theme.font_icon_sm,
                    0xE74A,
                    &ico_rc,
                    ink_on(p, hovered, p.focus),
                );

                SelectObject(hdc, HGDIOBJ(theme.font_semibold.0));
                SetTextColor(hdc, ink_on(p, hovered, p.text));
                let mut trc = RECT {
                    left: st.left + d.scale(22),
                    top: st.top,
                    right: st.right - d.scale(6),
                    bottom: st.bottom,
                };
                let mut lw: Vec<u16> = "Top".encode_utf16().collect();
                DrawTextW(
                    hdc,
                    &mut lw,
                    &mut trc,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
            }

            // Right-hand Details / Thumbnails view toggles
            for (rect_opt, target_kind, glyph, is_active) in [
                (
                    self.status_view_details_rect,
                    ChromeTarget::StatusViewDetails,
                    0xE8FDu16,
                    self.active_view_mode == FolderViewMode::Detailed,
                ),
                (
                    self.status_view_thumbs_rect,
                    ChromeTarget::StatusViewThumbnails,
                    0xEB9Fu16,
                    self.active_view_mode == FolderViewMode::Thumbnails,
                ),
            ] {
                if let Some(ref rc) = rect_opt {
                    if is_active {
                        let old_brush = SelectObject(hdc, HGDIOBJ(theme.brush_active.0));
                        let old_pen = SelectObject(hdc, HGDIOBJ(theme.pen_update_border.0));
                        let rad = d.scale(4);
                        let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, rad, rad);
                        let _ = SelectObject(hdc, old_brush);
                        let _ = SelectObject(hdc, old_pen);
                    } else if hover_target == Some(&target_kind) {
                        mark_hover(hdc, rc, theme);
                    }
                    let fg = if is_active {
                        p.on_highlight(p.focus)
                    } else if hover_target == Some(&target_kind) {
                        p.text
                    } else {
                        p.secondary
                    };
                    draw_glyph(hdc, theme.font_icon, glyph, rc, fg);
                }
            }
        }
    }
}

/// `normal`, or the colour that goes with the highlight when the item is drawn on one.
fn ink_on(p: &Palette, highlighted: bool, normal: COLORREF) -> COLORREF {
    if highlighted {
        p.on_highlight(normal)
    } else {
        normal
    }
}

/// Marks the hovered one of several items that can also be active. A contrast theme has a single
/// highlight, which belongs to the active item there, so the hovered one gets an outline.
unsafe fn mark_hover(hdc: HDC, rc: &RECT, theme: &ThemeResources) {
    unsafe {
        if theme.palette.is_high_contrast() {
            FrameRect(hdc, rc, theme.brush_focus);
        } else {
            FillRect(hdc, rc, theme.brush_sel);
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct StatusBarContext<'a> {
    pub notice: Option<&'a str>,
    pub drive_free_bytes: Option<u64>,
    pub hidden_shown: bool,
}

#[allow(dead_code)]
pub fn format_status_bar(tab: &TabState) -> String {
    format_status_bar_with_context(tab, None, false)
}

pub fn format_status_bar_with_context(
    tab: &TabState,
    drive_free_bytes: Option<u64>,
    hidden_shown: bool,
) -> String {
    if let Some(ref pend) = tab.pending
        && pend.show_overlay
    {
        return "Loading…".to_string();
    }
    if let Some(ref err) = tab.error
        && !err.after_partial
    {
        return "Folder unavailable".to_string();
    }
    if let Some(ref serr) = tab.search_error {
        return serr.clone();
    }
    let Some(ref c) = tab.committed else {
        if tab.search_in_progress {
            return format_searching_status(tab);
        }
        return "Ready".to_string();
    };
    let mut parts = Vec::new();
    let vis = c.ordered_indices.len();
    let total = c.stats.total_visible;
    if tab.search_in_progress {
        if vis > 0 {
            let noun = if vis == 1 { "match" } else { "matches" };
            parts.push(format!("{} {noun}", format_thousands(vis as u64)));
        }
        parts.push(format_searching_status(tab));
    } else if c.snapshot.is_recursive_search() {
        let backend = match tab.search_backend {
            Some(SearchBackend::Everything) => "Everything",
            Some(SearchBackend::Filesystem) | None => "Disk",
        };
        if tab.search_truncated {
            if let Some(total_ev) = tab.search_total_matches
                && (total_ev as usize) > vis
            {
                parts.push(format!(
                    "{} of {} matches in subfolders ({backend}) — Ctrl+Shift+F for all",
                    format_thousands(vis as u64),
                    format_thousands(total_ev as u64)
                ));
            } else {
                parts.push(format!(
                    "{}+ matches in subfolders ({backend})",
                    format_thousands(vis as u64)
                ));
            }
        } else {
            let noun = if vis == 1 { "match" } else { "matches" };
            parts.push(format!(
                "{} {noun} in subfolders ({backend})",
                format_thousands(vis as u64)
            ));
        }
    } else if !c.filter_text.is_empty() {
        parts.push(format!(
            "{} of {} items",
            format_thousands(vis as u64),
            format_thousands(total as u64)
        ));
    } else {
        let noun = if vis == 1 { "item" } else { "items" };
        parts.push(format!("{} {noun}", format_thousands(vis as u64)));
    }
    let sel_count = c.selected_keys.len();
    if sel_count > 0 {
        let mut size_sum: u64 = 0;
        let mut any_file = false;
        if sel_count.saturating_mul(4) < c.ordered_indices.len() && c.snapshot.finds_keys_fast() {
            for k in &c.selected_keys {
                if let Some(ei) = c.snapshot.find_by_key(k) {
                    let rec = &c.snapshot.entries[ei];
                    if !rec.is_dir() {
                        size_sum = size_sum.saturating_add(rec.size);
                        any_file = true;
                    }
                }
            }
        } else {
            for &ei in &c.ordered_indices {
                let idx = ei as usize;
                let rec = &c.snapshot.entries[idx];
                if !rec.is_dir() && c.snapshot.is_idx_in_key_set(idx, &c.selected_keys) {
                    size_sum = size_sum.saturating_add(rec.size);
                    any_file = true;
                }
            }
        }
        if any_file {
            parts.push(format!(
                "{sel_count} selected ({})",
                format_total_size_human(size_sum)
            ));
        } else {
            parts.push(format!("{sel_count} selected"));
        }
    }
    if let Some(free) = drive_free_bytes {
        parts.push(format!("{} free", format_total_size_human(free)));
    }
    if hidden_shown {
        parts.push("Hidden shown".to_string());
    }
    if !tab.search_in_progress {
        if c.is_streaming {
            parts.push("Loading…".to_string());
        } else if c.snapshot.truncated_reason.is_some() {
            parts.push("Incomplete listing".to_string());
        } else if c.is_dirty {
            parts.push("May be out of date".to_string());
        }
    }
    parts.join("   |   ")
}

fn format_searching_status(tab: &TabState) -> String {
    match tab.search_backend {
        Some(SearchBackend::Everything) => "Searching subfolders (Everything)…".to_string(),
        Some(SearchBackend::Filesystem) => {
            if let Some(dirs) = tab.search_dirs_scanned
                && dirs > 0
            {
                format!("Searching subfolders ({} folders)…", format_thousands(dirs))
            } else {
                "Searching subfolders…".to_string()
            }
        }
        None => "Searching subfolders…".to_string(),
    }
}

unsafe fn draw_glyph(
    hdc: HDC,
    font: windows::Win32::Graphics::Gdi::HFONT,
    code: u16,
    rc: &RECT,
    color: windows::Win32::Foundation::COLORREF,
) {
    unsafe {
        SelectObject(hdc, HGDIOBJ(font.0));
        SetTextColor(hdc, color);
        let mut buf = [code];
        let mut r = *rc;
        DrawTextW(
            hdc,
            &mut buf,
            &mut r,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
    }
}

fn rect_wh(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

fn inset_rect(r: RECT, dx: i32, dy: i32) -> RECT {
    RECT {
        left: r.left + dx,
        top: r.top + dy,
        right: (r.right - dx).max(r.left + dx + 8),
        bottom: (r.bottom - dy).max(r.top + dy + 8),
    }
}

fn pt_in_rect(x: i32, y: i32, r: &RECT) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

pub fn filter_cue_for_location(loc: &Location, subfolders: bool, regex: bool) -> String {
    if matches!(loc, Location::RecycleBin) {
        return if regex {
            "Regex in Recycle Bin".to_string()
        } else {
            "Filter items in Recycle Bin".to_string()
        };
    }
    if matches!(loc, Location::Archive { .. }) {
        return if regex {
            format!("Regex in {}", loc.title_name())
        } else {
            format!("Filter names in {}", loc.title_name())
        };
    }
    match (subfolders, regex) {
        (false, false) => format!("Filter names in {}", loc.title_name()),
        (true, false) => format!("Search subfolders in {}", loc.title_name()),
        (false, true) => format!("Regex in {}", loc.title_name()),
        (true, true) => format!("Regex in subfolders of {}", loc.title_name()),
    }
}

pub fn middle_click_folder_location(loc: &Location, name: &[u16]) -> Location {
    match loc {
        Location::ThisPc => Location::FsPath(WidePath::from_slice(name)),
        Location::RecycleBin => Location::RecycleBin,
        Location::FsPath(dir) => Location::FsPath(dir.join_child(name)),
        Location::Archive { archive, inner } => Location::Archive {
            archive: archive.clone(),
            inner: crate::fs::archive::join_inner_path(inner, &String::from_utf16_lossy(name)),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::sort::SortSpec;

    fn test_layout(num_tabs: usize, client_w: i32, client_h: i32) -> ChromeLayout {
        let d = DpiMetrics::from_dpi(96, false, false);
        let tabs: Vec<TabState> = (0..num_tabs)
            .map(|i| TabState::new(i as u64 + 1, Location::ThisPc, SortSpec::default(), false))
            .collect();
        let elig = CommandEligibility::compute(&tabs[0], false, false);
        ChromeLayout::compute(
            client_w,
            client_h,
            &d,
            &tabs,
            0,
            &elig,
            false,
            false,
            "",
            false,
            false,
            false,
            false,
            None,
            FolderViewMode::Detailed,
        )
    }

    #[test]
    fn tab_drop_index_tracks_midpoints_across_tabs() {
        let lay = test_layout(3, 1200, 800);
        assert_eq!(lay.tab_slots.len(), 3);

        let mid0 = (lay.tab_slots[0].rect.left + lay.tab_slots[0].rect.right) / 2;
        let mid1 = (lay.tab_slots[1].rect.left + lay.tab_slots[1].rect.right) / 2;
        let mid2 = (lay.tab_slots[2].rect.left + lay.tab_slots[2].rect.right) / 2;

        assert_eq!(lay.tab_drop_index(0), Some(0));
        assert_eq!(lay.tab_drop_index(mid0 - 1), Some(0));
        assert_eq!(lay.tab_drop_index(mid0), Some(1));
        assert_eq!(lay.tab_drop_index(mid1 - 1), Some(1));
        assert_eq!(lay.tab_drop_index(mid1), Some(2));
        assert_eq!(lay.tab_drop_index(mid2 - 1), Some(2));
        assert_eq!(lay.tab_drop_index(mid2), Some(3));
        assert_eq!(lay.tab_drop_index(1000), Some(3));

        let empty = ChromeLayout::default();
        assert_eq!(empty.tab_drop_index(50), None);
    }

    #[test]
    fn tab_drop_indicator_handles_a_scrolled_strip() {
        let mut lay = test_layout(4, 1200, 800);
        let r2 = lay.tab_slots[2].rect;
        let r3 = lay.tab_slots[3].rect;
        // Scrolled so that tab 2 is the first one shown.
        lay.tab_slots.drain(..2);
        assert_eq!(lay.tab_drop_index(r2.left), Some(2));
        assert_eq!(lay.tab_drop_indicator_x(2), Some(r2.left));
        assert_eq!(lay.tab_drop_indicator_x(3), Some((r2.right + r3.left) / 2));
        assert_eq!(lay.tab_drop_indicator_x(4), Some(r3.right + 2));
    }

    #[test]
    fn status_action_pill_hit_tests_and_clears() {
        let d = DpiMetrics::from_dpi(96, false, false);
        let mut lay = test_layout(1, 1000, 700);
        assert_eq!(lay.status_action_rect, None);
        assert_eq!(lay.status_action_label, None);

        lay.set_status_action(1000, &d, Some("Show files"));
        let sr = lay.status_action_rect.expect("status action rect");
        assert_eq!(lay.status_action_label.as_deref(), Some("Show files"));

        let cx = (sr.left + sr.right) / 2;
        let cy = (sr.top + sr.bottom) / 2;
        assert_eq!(lay.hit_test(cx, cy), Some(ChromeTarget::StatusAction));
        assert_ne!(
            lay.hit_test(sr.left - 5, cy),
            Some(ChromeTarget::StatusAction)
        );
        assert_ne!(
            lay.hit_test(sr.right + 5, cy),
            Some(ChromeTarget::StatusAction)
        );

        lay.set_status_action(1000, &d, None);
        assert_eq!(lay.status_action_rect, None);
        assert_eq!(lay.hit_test(cx, cy), None);
    }

    #[test]
    fn scroll_top_pill_hit_tests_and_coexists_with_status_action() {
        let d = DpiMetrics::from_dpi(96, false, false);
        let mut lay = test_layout(1, 1000, 700);
        assert_eq!(lay.scroll_top_rect, None);

        lay.set_scroll_top(1000, &d, true);
        let st = lay.scroll_top_rect.expect("scroll top rect");
        let st_cx = (st.left + st.right) / 2;
        let st_cy = (st.top + st.bottom) / 2;
        assert_eq!(lay.hit_test(st_cx, st_cy), Some(ChromeTarget::ScrollToTop));
        assert_eq!(
            ChromeLayout::target_command(&ChromeTarget::ScrollToTop),
            Some(Command::ScrollToTop)
        );

        lay.set_status_action(1000, &d, Some("Show files"));
        let sr = lay.status_action_rect.expect("status action rect");
        assert!(sr.right < st.left);
        assert_eq!(
            lay.hit_test((sr.left + sr.right) / 2, (sr.top + sr.bottom) / 2),
            Some(ChromeTarget::StatusAction)
        );
        assert_eq!(lay.hit_test(st_cx, st_cy), Some(ChromeTarget::ScrollToTop));

        lay.set_scroll_top(1000, &d, false);
        assert_eq!(lay.scroll_top_rect, None);
        assert_eq!(lay.hit_test(st_cx, st_cy), None);
    }

    #[test]
    fn status_view_toggles_hit_test_and_coexist_with_pills() {
        let d = DpiMetrics::from_dpi(96, false, false);
        let mut lay = test_layout(1, 1000, 700);
        let dr = lay.status_view_details_rect.expect("details rect");
        let tr = lay.status_view_thumbs_rect.expect("thumbs rect");
        assert!(dr.right < tr.left);

        assert_eq!(
            lay.hit_test((dr.left + dr.right) / 2, (dr.top + dr.bottom) / 2),
            Some(ChromeTarget::StatusViewDetails)
        );
        assert_eq!(
            lay.hit_test((tr.left + tr.right) / 2, (tr.top + tr.bottom) / 2),
            Some(ChromeTarget::StatusViewThumbnails)
        );
        assert_eq!(
            ChromeLayout::target_command(&ChromeTarget::StatusViewDetails),
            Some(Command::SetFolderView(FolderViewMode::Detailed))
        );
        assert_eq!(
            ChromeLayout::target_command(&ChromeTarget::StatusViewThumbnails),
            Some(Command::SetFolderView(FolderViewMode::Thumbnails))
        );

        lay.set_scroll_top(1000, &d, true);
        lay.set_status_action(1000, &d, Some("Show files"));
        let st = lay.scroll_top_rect.expect("scroll top rect");
        let sr = lay.status_action_rect.expect("status action rect");
        assert!(sr.right < st.left);
        assert!(st.right < dr.left);
    }

    #[test]
    fn filter_inline_toggles_hit_test_and_status_formatting() {
        let lay = test_layout(1, 1200, 800);
        let sr = lay.filter_subfolders_rect.expect("subfolders toggle rect");
        let rr = lay.filter_regex_rect.expect("regex toggle rect");
        assert_eq!(
            lay.hit_test((sr.left + sr.right) / 2, (sr.top + sr.bottom) / 2),
            Some(ChromeTarget::FilterSubfolders)
        );
        assert_eq!(
            lay.hit_test((rr.left + rr.right) / 2, (rr.top + rr.bottom) / 2),
            Some(ChromeTarget::FilterRegex)
        );
        assert_eq!(
            ChromeLayout::target_command(&ChromeTarget::FilterSubfolders),
            Some(Command::ToggleSearchSubfolders)
        );
        assert_eq!(
            ChromeLayout::target_command(&ChromeTarget::FilterRegex),
            Some(Command::ToggleSearchRegex)
        );

        let loc = Location::FsPath(WidePath::from_str_lossless(r"D:\"));
        assert_eq!(
            filter_cue_for_location(&loc, false, false),
            "Filter names in D:"
        );
        assert_eq!(
            filter_cue_for_location(&loc, true, false),
            "Search subfolders in D:"
        );
        assert_eq!(filter_cue_for_location(&loc, false, true), "Regex in D:");
        assert_eq!(
            filter_cue_for_location(&loc, true, true),
            "Regex in subfolders of D:"
        );

        let mut tab = TabState::new(1, loc, SortSpec::default(), false);
        tab.search_in_progress = true;
        tab.search_backend = Some(SearchBackend::Everything);
        assert_eq!(
            format_status_bar(&tab),
            "Searching subfolders (Everything)…"
        );

        tab.search_backend = Some(SearchBackend::Filesystem);
        tab.search_dirs_scanned = Some(1240);
        assert_eq!(
            format_status_bar(&tab),
            "Searching subfolders (1,240 folders)…"
        );

        tab.search_error = Some("Invalid regular expression: unclosed group".to_string());
        assert!(format_status_bar(&tab).contains("Invalid regular expression"));
    }

    #[test]
    fn status_bar_context_and_chrome_hit_test_helpers() {
        let d = DpiMetrics::from_dpi(96, false, false);
        let loc = Location::FsPath(WidePath::from_str_lossless(r"C:\Users\Alex\Docs"));
        let mut tab = TabState::new(1, loc.clone(), SortSpec::default(), true);
        let mut snap = crate::model::entry::DirSnapshot::new(std::sync::Arc::new(
            WidePath::from_str_lossless(r"C:\Users\Alex\Docs"),
        ));
        snap.is_complete = true;
        tab.committed = Some(crate::model::tab::CommittedView {
            location: loc.clone(),
            snapshot: std::sync::Arc::new(snap),
            ordered_indices: Vec::new(),
            base_sorted: None,
            stats: Default::default(),
            sort: SortSpec::default(),
            filter_text: String::new(),
            show_hidden: true,
            selected_keys: Default::default(),
            focused_key: None,
            top_anchor_key: None,
            keep_focused_visible: true,
            is_streaming: false,
            is_dirty: false,
        });
        let status = format_status_bar_with_context(&tab, Some(10 * 1024 * 1024 * 1024), true);
        assert!(status.contains("10.00 GB free"));
        assert!(status.contains("Hidden shown"));

        let tabs = vec![tab];
        let elig = CommandEligibility::compute(&tabs[0], false, false);
        let lay = ChromeLayout::compute(
            1200,
            800,
            &d,
            &tabs,
            0,
            &elig,
            false,
            false,
            "",
            false,
            false,
            false,
            false,
            None,
            FolderViewMode::Detailed,
        );
        let tab0 = &lay.tab_slots[0].rect;
        assert_eq!(
            lay.hit_test_tab((tab0.left + tab0.right) / 2, (tab0.top + tab0.bottom) / 2),
            Some(0)
        );
        assert!(!lay.breadcrumb_separators.is_empty());
        let (sep_rc, sep_loc) = &lay.breadcrumb_separators[0];
        assert_eq!(
            lay.hit_test_breadcrumb_separator(
                (sep_rc.left + sep_rc.right) / 2,
                (sep_rc.top + sep_rc.bottom) / 2
            ),
            Some((*sep_rc, sep_loc.clone()))
        );
    }

    #[test]
    fn tab_strip_includes_gaps_and_keeps_active_tab_visible_on_overflow() {
        let d = DpiMetrics::from_dpi(96, false, false);
        let mk_tabs = |n: usize| -> Vec<TabState> {
            (0..n)
                .map(|i| {
                    TabState::new(
                        (i + 1) as u64,
                        Location::FsPath(WidePath::from_str_lossless(&format!(r"C:\Tab{i}"))),
                        SortSpec::default(),
                        false,
                    )
                })
                .collect()
        };

        for (width, count) in [(540, 3usize), (1080, 6usize), (1080, 12usize)] {
            let tabs = mk_tabs(count);
            let active = count - 1;
            let elig = CommandEligibility::compute(&tabs[active], false, false);
            let lay = ChromeLayout::compute(
                width,
                700,
                &d,
                &tabs,
                active,
                &elig,
                false,
                false,
                "",
                false,
                false,
                false,
                false,
                None,
                FolderViewMode::Detailed,
            );
            assert!(
                lay.tab_slots.iter().any(|s| s.index == active && s.active),
                "last tab ({active}) must be visible at width={width} count={count}"
            );
            if count <= 6 {
                assert_eq!(
                    lay.tab_slots.len(),
                    count,
                    "all {count} tabs should fit cleanly at width={width} when gaps are accounted for"
                );
            } else {
                assert!(lay.tab_overflow_rect.is_some());
            }
            let last_slot = lay.tab_slots.last().unwrap();
            let new_tab = lay.new_tab_rect.unwrap();
            assert!(
                last_slot.rect.right < new_tab.left,
                "tabs must not overlap + button"
            );
            assert!(
                new_tab.right <= width,
                "+ button must stay inside client width={width}"
            );
        }
    }

    #[test]
    fn chrome_keyboard_focus_skips_disabled_buttons_and_formats_accessible_names() {
        let mk = |target: ChromeTarget, label: &'static str, enabled: bool, dropdown: bool| {
            ChromeButton {
                target,
                rect: RECT::default(),
                glyph: 0,
                label,
                tooltip: label,
                enabled,
                accent_glyph: false,
                has_dropdown: dropdown,
                active_badge: false,
            }
        };
        let buttons = vec![
            mk(ChromeTarget::NavBack, "Back", false, false),
            mk(ChromeTarget::CmdNewFolder, "New", true, true),
            mk(ChromeTarget::CmdCut, "Cut", false, false),
            mk(ChromeTarget::CmdMore, "More", true, true),
        ];

        assert_eq!(next_enabled_chrome_index(&buttons, None, 0), Some(1));
        assert_eq!(next_enabled_chrome_index(&buttons, Some(1), 1), Some(3));
        assert_eq!(next_enabled_chrome_index(&buttons, Some(3), 1), Some(1));
        assert_eq!(next_enabled_chrome_index(&buttons, Some(1), -1), Some(3));

        assert_eq!(
            format_chrome_button_accessible_name(&buttons[0]),
            "Back, disabled"
        );
        assert_eq!(
            format_chrome_button_accessible_name(&buttons[1]),
            "New, menu"
        );
    }

    #[test]
    fn contrast_themes_show_each_state_readably_and_apart() {
        use crate::ui::theme::contrast_test::{Painted, THEMES};
        // Twice the size, so that thin strokes reach their full colour.
        let d = DpiMetrics::from_dpi(192, false, false);
        let (w, h) = (2400, 1200);
        let tabs: Vec<TabState> = (0..3)
            .map(|i| {
                let location = Location::FsPath(WidePath::from_str_lossless(r"C:\One\Two"));
                TabState::new(i + 1, location, SortSpec::default(), false)
            })
            .collect();
        let elig = CommandEligibility::compute(&tabs[0], true, false);
        let layout = |toggles_on: bool, view_mode| {
            let mut lay = ChromeLayout::compute(
                w,
                h,
                &d,
                &tabs,
                0,
                &elig,
                false,
                false,
                "x",
                toggles_on,
                toggles_on,
                false,
                false,
                Some("Update"),
                view_mode,
            );
            lay.set_status_action(w, &d, Some("Cancel"));
            lay
        };
        let on = layout(true, FolderViewMode::Detailed);
        let off = layout(false, FolderViewMode::Thumbnails);
        let inner = |rc: &RECT| RECT {
            left: rc.left + 8,
            top: rc.top + 8,
            right: rc.right - 8,
            bottom: rc.bottom - 8,
        };

        for (name, colors) in THEMES {
            let theme = ThemeResources::new(Palette::from_contrast_colors(colors), 192);
            let paint = |lay: &ChromeLayout, hover: Option<&ChromeTarget>| {
                Painted::new(w, h, |dc| {
                    let status = StatusBarContext::default();
                    lay.paint_with_status(
                        dc, w, h, &d, &theme, &tabs[0], false, "x", hover, status,
                    );
                })
            };
            let check = |image: &Painted, rc: &RECT, ground: COLORREF, what: &str| {
                let (found, contrast) = image.legibility(&inner(rc));
                assert_eq!(found, ground, "{name}: background of {what}");
                assert!(contrast >= 3.0, "{name}: {what} has contrast {contrast:.1}");
            };
            let (page, lit) = (colors.window, colors.highlight);
            let (all_on, all_off) = (paint(&on, None), paint(&off, None));

            check(&all_on, &on.tab_slots[0].rect, lit, "active tab");
            check(&all_on, &on.tab_slots[1].rect, page, "other tab");
            let toggles = [
                (
                    on.filter_subfolders_rect,
                    ChromeTarget::FilterSubfolders,
                    "subfolders",
                ),
                (on.filter_regex_rect, ChromeTarget::FilterRegex, "regex"),
                (
                    on.status_view_details_rect,
                    ChromeTarget::StatusViewDetails,
                    "details view",
                ),
            ];
            for (rect, target, what) in toggles {
                let rect = rect.unwrap();
                check(&all_on, &rect, lit, what);
                check(&all_off, &rect, page, what);
                // A hovered toggle looks neither idle nor active.
                let hovered = paint(&off, Some(&target));
                check(&hovered, &rect, page, what);
                assert!(hovered.region(&rect) != all_off.region(&rect), "{name}");
            }

            let pills = [
                (on.update_pill_rect, ChromeTarget::CmdUpdate, "update"),
                (on.status_action_rect, ChromeTarget::StatusAction, "action"),
            ];
            for (rect, target, what) in pills {
                let rect = rect.unwrap();
                check(&all_on, &rect, page, what);
                check(&paint(&on, Some(&target)), &rect, lit, what);
            }

            let hovered = paint(&on, Some(&ChromeTarget::NewTab));
            check(&hovered, &on.new_tab_rect.unwrap(), lit, "new tab");
            let part = on
                .breadcrumb_slots
                .iter()
                .find(|s| s.target.is_some())
                .unwrap();
            let target = ChromeTarget::BreadcrumbSegment(part.target.clone().unwrap());
            check(&paint(&on, Some(&target)), &part.rect, lit, "breadcrumb");
            for b in &on.buttons {
                check(&all_on, &b.rect, page, b.tooltip);
                if b.enabled {
                    check(&paint(&on, Some(&b.target)), &b.rect, lit, b.tooltip);
                }
            }
        }
    }
}
