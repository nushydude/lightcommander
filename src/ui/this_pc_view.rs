use crate::model::location::WidePath;
use crate::ui::dpi::scale_dip;
use crate::ui::theme::{Palette, ThemeKind, make_font, read_text_scale_factor, rgb_ref};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Once;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, CreateSolidBrush,
    DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC,
    DeleteObject, DrawTextW, EndPaint, FillRect, FrameRect, HBRUSH, HDC, HFONT, HGDIOBJ, HPEN,
    InflateRect, InvalidateRect, PAINTSTRUCT, PS_SOLID, RoundRect, SRCCOPY, SelectObject,
    SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::Accessibility::NotifyWinEvent;
use windows::Win32::UI::Controls::SetScrollInfo;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_CONTROL, VK_DOWN,
    VK_END, VK_HOME, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DI_NORMAL, DefWindowProcW,
    DrawIconEx, GWLP_USERDATA, GetClientRect, GetScrollInfo, GetWindowLongPtrW, HICON, IDC_ARROW,
    LoadCursorW, RegisterClassExW, SB_BOTTOM, SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN, SB_PAGEUP,
    SB_THUMBTRACK, SB_TOP, SB_VERT, SCROLLINFO, SIF_ALL, SIF_PAGE, SIF_POS, SIF_RANGE,
    SendMessageW, SetCursor, SetWindowLongPtrW, SetWindowTextW, WM_APP, WM_CHAR, WM_ERASEBKGND,
    WM_GETDLGCODE, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_RBUTTONDOWN, WM_SETCURSOR,
    WM_SETFOCUS, WM_SIZE, WM_VSCROLL, WNDCLASSEXW, WS_CHILD, WS_CLIPSIBLINGS, WS_TABSTOP,
    WS_VSCROLL,
};
use windows::core::PCWSTR;

const WM_MOUSELEAVE_MSG: u32 = 0x02A3;

pub const WM_APP_THIS_PC: u32 = WM_APP + 22;

pub const THIS_PC_ACT_SELECT_SINGLE: usize = 1;
pub const THIS_PC_ACT_TOGGLE_SELECT: usize = 2;
pub const THIS_PC_ACT_RANGE_SELECT: usize = 3;
pub const THIS_PC_ACT_CLEAR_SELECT: usize = 4;
pub const THIS_PC_ACT_ACTIVATE: usize = 5;
pub const THIS_PC_ACT_MIDDLE_OPEN: usize = 6;
pub const THIS_PC_ACT_EJECT: usize = 7;
pub const THIS_PC_ACT_CONTEXT_SELECT: usize = 8;
pub const THIS_PC_ACT_SELECT_ALL: usize = 9;
pub const THIS_PC_ACT_MOVE_FOCUS: usize = 10;
pub const THIS_PC_ACT_EXTEND_FOCUS: usize = 11;

const HEADER_LEFT_DIP: i32 = 12;
const HEADER_TOP_DIP: i32 = 10;
const HEADER_H_DIP: i32 = 24;
const HEADER_TO_GRID_GAP_DIP: i32 = 8;
const GRID_LEFT_DIP: i32 = 16;
const GRID_RIGHT_DIP: i32 = 16;
const GRID_BOTTOM_DIP: i32 = 16;
const TILE_W_DIP: i32 = 244;
const TILE_H_DIP: i32 = 54;
const COL_GAP_DIP: i32 = 8;
const ROW_GAP_DIP: i32 = 4;

const DLGC_WANTARROWS_VAL: isize = 0x0001;
const DLGC_WANTCHARS_VAL: isize = 0x0080;
const EVENT_OBJECT_NAMECHANGE_ID: u32 = 0x800C;
const OBJID_CLIENT_ID: i32 = -4;

/// Formats a concise screen-reader accessible label for a This PC drive tile,
/// including capacity/subtitle, selection state, ejectable hint, and 1-based position.
pub fn format_drive_accessible_name(item: &ThisPcDriveItem, idx: usize, total: usize) -> String {
    let mut parts = Vec::with_capacity(4);
    parts.push(item.title.clone());
    if !item.subtitle.is_empty() {
        parts.push(item.subtitle.clone());
    }
    if item.selected {
        parts.push("selected".to_string());
    }
    if item.ejectable {
        parts.push("ejectable".to_string());
    }
    if total > 0 {
        format!("{} ({} of {})", parts.join(", "), idx + 1, total)
    } else {
        parts.join(", ")
    }
}

#[derive(Clone, Debug)]
pub struct ThisPcDriveItem {
    pub root: WidePath,
    pub letter: char,
    pub title: String,
    pub subtitle: String,
    pub used_fraction: Option<f64>,
    pub icon: HICON,
    pub ejectable: bool,
    pub selected: bool,
    pub focused: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThisPcHit {
    Header,
    TileEject(usize),
    Tile(usize),
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThisPcGridLayout {
    pub header_rect: RECT,
    pub cols: usize,
    pub tile_w: i32,
    pub tile_h: i32,
    pub col_gap: i32,
    pub row_gap: i32,
    pub grid_left: i32,
    pub grid_top: i32,
    pub content_h: i32,
}

pub fn compute_grid_layout(
    client_w: i32,
    item_count: usize,
    collapsed: bool,
    dpi: u32,
) -> ThisPcGridLayout {
    let s = |dip: i32| scale_dip(dip, dpi);
    let header_left = s(HEADER_LEFT_DIP);
    let header_top = s(HEADER_TOP_DIP);
    let header_h = s(HEADER_H_DIP);
    let header_rect = RECT {
        left: header_left,
        top: header_top,
        right: (client_w - s(GRID_RIGHT_DIP)).max(header_left + 1),
        bottom: header_top + header_h,
    };

    let grid_left = s(GRID_LEFT_DIP);
    let grid_right = s(GRID_RIGHT_DIP);
    let grid_top = header_rect.bottom + s(HEADER_TO_GRID_GAP_DIP);
    let avail_w = (client_w - grid_left - grid_right).max(1);
    let tile_w = s(TILE_W_DIP).min(avail_w);
    let tile_h = s(TILE_H_DIP);
    let col_gap = s(COL_GAP_DIP);
    let row_gap = s(ROW_GAP_DIP);
    let cols = (((avail_w + col_gap) / (tile_w + col_gap).max(1)).max(1)) as usize;

    let content_h = if collapsed || item_count == 0 {
        header_rect.bottom + s(GRID_BOTTOM_DIP)
    } else {
        let rows = item_count.div_ceil(cols);
        let grid_h =
            (rows as i32) * tile_h + (rows.saturating_sub(1) as i32) * row_gap + s(GRID_BOTTOM_DIP);
        grid_top + grid_h
    };

    ThisPcGridLayout {
        header_rect,
        cols,
        tile_w,
        tile_h,
        col_gap,
        row_gap,
        grid_left,
        grid_top,
        content_h,
    }
}

pub fn tile_rect(layout: &ThisPcGridLayout, idx: usize, scroll_y: i32) -> RECT {
    let col = (idx % layout.cols.max(1)) as i32;
    let row = (idx / layout.cols.max(1)) as i32;
    let left = layout.grid_left + col * (layout.tile_w + layout.col_gap);
    let top = layout.grid_top + row * (layout.tile_h + layout.row_gap) - scroll_y;
    RECT {
        left,
        top,
        right: left + layout.tile_w,
        bottom: top + layout.tile_h,
    }
}

pub fn eject_tile_rect(tile: &RECT, dpi: u32) -> RECT {
    let size = scale_dip(18, dpi);
    let right = tile.right - scale_dip(4, dpi);
    let top = tile.top + scale_dip(2, dpi);
    RECT {
        left: right - size,
        top,
        right,
        bottom: top + size,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn hit_test_grid(
    layout: &ThisPcGridLayout,
    items: &[ThisPcDriveItem],
    collapsed: bool,
    scroll_y: i32,
    x: i32,
    y: i32,
    dpi: u32,
    hover_idx: Option<usize>,
) -> ThisPcHit {
    let hdr = RECT {
        left: layout.header_rect.left,
        top: layout.header_rect.top - scroll_y,
        right: layout.header_rect.right,
        bottom: layout.header_rect.bottom - scroll_y,
    };
    if pt_in_rect(&hdr, x, y) {
        return ThisPcHit::Header;
    }
    if collapsed {
        return ThisPcHit::Empty;
    }
    for (idx, item) in items.iter().enumerate() {
        let rc = tile_rect(layout, idx, scroll_y);
        if pt_in_rect(&rc, x, y) {
            if item.ejectable && (item.selected || hover_idx == Some(idx)) {
                let ej = eject_tile_rect(&rc, dpi);
                if pt_in_rect(&ej, x, y) {
                    return ThisPcHit::TileEject(idx);
                }
            }
            return ThisPcHit::Tile(idx);
        }
    }
    ThisPcHit::Empty
}

#[inline]
fn pt_in_rect(rc: &RECT, x: i32, y: i32) -> bool {
    x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
}

struct ThisPcPaintResources {
    palette: Palette,
    header_color: COLORREF,
    font_body: HFONT,
    font_secondary: HFONT,
    font_icon: HFONT,
    font_icon_sm: HFONT,
    brush_page: HBRUSH,
    brush_sel: HBRUSH,
    brush_inactive_sel: HBRUSH,
    brush_sel_text: HBRUSH,
    brush_hover: HBRUSH,
    brush_bar_border: HBRUSH,
    brush_bar_track: HBRUSH,
    brush_bar_blue: HBRUSH,
    brush_bar_red: HBRUSH,
    pen_hover: HPEN,
    pen_sel: HPEN,
    pen_sel_focus: HPEN,
}

impl ThisPcPaintResources {
    fn new(palette: Palette, dpi: u32) -> Self {
        let text_scale = read_text_scale_factor();
        let scaled_font = |dip: i32| -> i32 {
            let px = scale_dip(dip, dpi);
            -((px * text_scale as i32 + 50) / 100)
        };
        let (header_color, hover_fill, hover_border, bar_border, bar_track, bar_blue, bar_red) =
            match palette.kind {
                ThemeKind::Light => (
                    rgb_ref(0x1E, 0x39, 0x5B),
                    rgb_ref(0xEE, 0xF3, 0xEC),
                    rgb_ref(0xD4, 0xDF, 0xD2),
                    rgb_ref(0xBC, 0xBC, 0xBC),
                    rgb_ref(0xE6, 0xE6, 0xE6),
                    rgb_ref(0x00, 0x70, 0xCB),
                    rgb_ref(0xDA, 0x26, 0x26),
                ),
                ThemeKind::Dark => (
                    rgb_ref(0x8B, 0xB8, 0xE8),
                    rgb_ref(0x23, 0x29, 0x25),
                    rgb_ref(0x36, 0x42, 0x3A),
                    rgb_ref(0x4E, 0x55, 0x50),
                    rgb_ref(0x32, 0x37, 0x34),
                    rgb_ref(0x2B, 0x90, 0xD9),
                    rgb_ref(0xE0, 0x48, 0x48),
                ),
                ThemeKind::HighContrast => (
                    palette.text,
                    // Only a selected tile is filled; a hovered one gets an outline.
                    palette.page,
                    palette.divider,
                    palette.divider,
                    palette.bar,
                    palette.selection,
                    palette.danger,
                ),
            };
        unsafe {
            Self {
                palette,
                header_color,
                font_body: make_font("Segoe UI", scaled_font(14), 400),
                font_secondary: make_font("Segoe UI", scaled_font(12), 400),
                font_icon: make_font("Segoe Fluent Icons", -scale_dip(15, dpi), 400),
                font_icon_sm: make_font("Segoe Fluent Icons", -scale_dip(10, dpi), 400),
                brush_page: CreateSolidBrush(palette.page),
                brush_sel: CreateSolidBrush(palette.selection),
                brush_sel_text: CreateSolidBrush(palette.selection_text),
                brush_inactive_sel: CreateSolidBrush(palette.inactive_selection),
                brush_hover: CreateSolidBrush(hover_fill),
                brush_bar_border: CreateSolidBrush(bar_border),
                brush_bar_track: CreateSolidBrush(bar_track),
                brush_bar_blue: CreateSolidBrush(bar_blue),
                brush_bar_red: CreateSolidBrush(bar_red),
                pen_hover: CreatePen(PS_SOLID, 1, hover_border),
                pen_sel: CreatePen(PS_SOLID, 1, palette.divider),
                pen_sel_focus: CreatePen(PS_SOLID, 1, palette.focus),
            }
        }
    }
}

impl Drop for ThisPcPaintResources {
    fn drop(&mut self) {
        unsafe {
            for obj in [
                HGDIOBJ(self.font_body.0),
                HGDIOBJ(self.font_secondary.0),
                HGDIOBJ(self.font_icon.0),
                HGDIOBJ(self.font_icon_sm.0),
                HGDIOBJ(self.brush_page.0),
                HGDIOBJ(self.brush_sel.0),
                HGDIOBJ(self.brush_inactive_sel.0),
                HGDIOBJ(self.brush_sel_text.0),
                HGDIOBJ(self.brush_hover.0),
                HGDIOBJ(self.brush_bar_border.0),
                HGDIOBJ(self.brush_bar_track.0),
                HGDIOBJ(self.brush_bar_blue.0),
                HGDIOBJ(self.brush_bar_red.0),
                HGDIOBJ(self.pen_hover.0),
                HGDIOBJ(self.pen_sel.0),
                HGDIOBJ(self.pen_sel_focus.0),
            ] {
                if !obj.0.is_null() {
                    let _ = DeleteObject(obj);
                }
            }
        }
    }
}

struct ThisPcInner {
    hwnd: HWND,
    parent: HWND,
    items: Vec<ThisPcDriveItem>,
    collapsed: bool,
    scroll_y: i32,
    dpi: u32,
    res: ThisPcPaintResources,
    window_active: bool,
    has_focus: bool,
    hover: Option<ThisPcHit>,
    tracking_leave: bool,
}

impl ThisPcInner {
    fn client_size(&self) -> (i32, i32) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        ((rc.right - rc.left).max(1), (rc.bottom - rc.top).max(1))
    }

    fn layout(&self) -> ThisPcGridLayout {
        let (w, _) = self.client_size();
        compute_grid_layout(w, self.items.len(), self.collapsed, self.dpi)
    }

    fn hover_tile_idx(&self) -> Option<usize> {
        match self.hover {
            Some(ThisPcHit::Tile(i) | ThisPcHit::TileEject(i)) => Some(i),
            _ => None,
        }
    }

    fn focused_item_idx(&self) -> Option<usize> {
        self.items.iter().position(|it| it.focused)
    }

    fn update_scrollbar(&mut self) {
        let (_, view_h) = self.client_size();
        let layout = self.layout();
        let max_scroll = (layout.content_h - view_h).max(0);
        self.scroll_y = self.scroll_y.clamp(0, max_scroll);
        let si = SCROLLINFO {
            cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
            nMin: 0,
            nMax: layout.content_h.max(1) - 1,
            nPage: view_h.max(1) as u32,
            nPos: self.scroll_y,
            ..Default::default()
        };
        unsafe {
            SetScrollInfo(self.hwnd, SB_VERT, &si, true);
        }
    }

    fn ensure_tile_visible(&mut self, idx: usize) {
        if self.collapsed || idx >= self.items.len() {
            return;
        }
        let (_, view_h) = self.client_size();
        let layout = self.layout();
        let rc = tile_rect(&layout, idx, self.scroll_y);
        let margin = scale_dip(8, self.dpi);
        if rc.top < margin {
            self.scroll_y = (self.scroll_y + rc.top - margin).max(0);
            self.update_scrollbar();
        } else if rc.bottom + margin > view_h {
            self.scroll_y += (rc.bottom + margin) - view_h;
            self.update_scrollbar();
        }
    }

    fn repaint(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn sync_accessible_name(&self) {
        let name =
            if let Some((idx, item)) = self.items.iter().enumerate().find(|(_, it)| it.focused) {
                format_drive_accessible_name(item, idx, self.items.len())
            } else {
                format!("This PC, Devices and drives ({})", self.items.len())
            };
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let _ = SetWindowTextW(self.hwnd, PCWSTR(wide.as_ptr()));
            if self.has_focus {
                NotifyWinEvent(EVENT_OBJECT_NAMECHANGE_ID, self.hwnd, OBJID_CLIENT_ID, 0);
            }
        }
    }

    fn notify_parent(&self, action: usize, idx: isize) {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                Some(self.parent),
                WM_APP_THIS_PC,
                WPARAM(action),
                LPARAM(idx),
            );
        }
    }

    fn paint(&self, hdc: HDC) {
        let (w, h) = self.client_size();
        let layout = compute_grid_layout(w, self.items.len(), self.collapsed, self.dpi);
        let active_focus = self.has_focus && self.window_active;

        unsafe {
            let mem_dc = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, w, h);
            let old_bmp = if !mem_dc.is_invalid() && !bmp.is_invalid() {
                SelectObject(mem_dc, HGDIOBJ(bmp.0))
            } else {
                HGDIOBJ::default()
            };
            let draw_dc = if !mem_dc.is_invalid() && !bmp.is_invalid() {
                mem_dc
            } else {
                hdc
            };

            let full_rc = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            };
            FillRect(draw_dc, &full_rc, self.res.brush_page);
            SetBkMode(draw_dc, TRANSPARENT);

            // Group header: chevron + "Devices and drives"
            let hdr_rc = RECT {
                left: layout.header_rect.left,
                top: layout.header_rect.top - self.scroll_y,
                right: layout.header_rect.right,
                bottom: layout.header_rect.bottom - self.scroll_y,
            };
            if hdr_rc.bottom > 0 && hdr_rc.top < h {
                if self.hover == Some(ThisPcHit::Header) {
                    let old_pen = SelectObject(draw_dc, HGDIOBJ(self.res.pen_hover.0));
                    let old_br = SelectObject(draw_dc, HGDIOBJ(self.res.brush_hover.0));
                    let r = scale_dip(3, self.dpi);
                    let _ = RoundRect(
                        draw_dc,
                        hdr_rc.left,
                        hdr_rc.top,
                        hdr_rc.right,
                        hdr_rc.bottom,
                        r,
                        r,
                    );
                    SelectObject(draw_dc, old_pen);
                    SelectObject(draw_dc, old_br);
                }

                let chev_w = scale_dip(18, self.dpi);
                let mut chev_rc = RECT {
                    left: hdr_rc.left + scale_dip(4, self.dpi),
                    top: hdr_rc.top,
                    right: hdr_rc.left + scale_dip(4, self.dpi) + chev_w,
                    bottom: hdr_rc.bottom,
                };
                let old_font = SelectObject(draw_dc, HGDIOBJ(self.res.font_icon_sm.0));
                SetTextColor(draw_dc, self.res.palette.secondary);
                let mut chev = [if self.collapsed { 0xE76Cu16 } else { 0xE70Du16 }];
                let _ = DrawTextW(
                    draw_dc,
                    &mut chev,
                    &mut chev_rc,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );

                SelectObject(draw_dc, HGDIOBJ(self.res.font_body.0));
                SetTextColor(draw_dc, self.res.header_color);
                let mut label_rc = RECT {
                    left: chev_rc.right + scale_dip(2, self.dpi),
                    top: hdr_rc.top,
                    right: hdr_rc.right - scale_dip(6, self.dpi),
                    bottom: hdr_rc.bottom,
                };
                let mut hdr_w: Vec<u16> = "Devices and drives".encode_utf16().collect();
                let _ = DrawTextW(
                    draw_dc,
                    &mut hdr_w,
                    &mut label_rc,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                );
                SelectObject(draw_dc, old_font);
            }

            // Drive tiles
            if !self.collapsed {
                let hover_tile = self.hover_tile_idx();
                let radius = scale_dip(3, self.dpi);
                let icon_size = scale_dip(44, self.dpi);
                let icon_pad_l = scale_dip(6, self.dpi);
                let text_gap = scale_dip(8, self.dpi);
                let pad_r = scale_dip(8, self.dpi);

                for (idx, item) in self.items.iter().enumerate() {
                    let rc = tile_rect(&layout, idx, self.scroll_y);
                    if rc.bottom <= 0 || rc.top >= h {
                        continue;
                    }
                    let is_hovered = hover_tile == Some(idx);

                    if item.selected {
                        let br = if active_focus {
                            self.res.brush_sel
                        } else {
                            self.res.brush_inactive_sel
                        };
                        let pen = if item.focused && active_focus {
                            self.res.pen_sel_focus
                        } else {
                            self.res.pen_sel
                        };
                        let old_pen = SelectObject(draw_dc, HGDIOBJ(pen.0));
                        let old_br = SelectObject(draw_dc, HGDIOBJ(br.0));
                        let _ = RoundRect(
                            draw_dc, rc.left, rc.top, rc.right, rc.bottom, radius, radius,
                        );
                        SelectObject(draw_dc, old_pen);
                        SelectObject(draw_dc, old_br);
                        if self.res.palette.is_high_contrast() && item.focused && active_focus {
                            // An outline at the edge of the fill would merge with the page.
                            let inset = -scale_dip(3, self.dpi);
                            let mut mark = rc;
                            let _ = InflateRect(&mut mark, inset, inset);
                            let _ = FrameRect(draw_dc, &mark, self.res.brush_sel_text);
                        }
                    } else if is_hovered {
                        let old_pen = SelectObject(draw_dc, HGDIOBJ(self.res.pen_hover.0));
                        let old_br = SelectObject(draw_dc, HGDIOBJ(self.res.brush_hover.0));
                        let _ = RoundRect(
                            draw_dc, rc.left, rc.top, rc.right, rc.bottom, radius, radius,
                        );
                        SelectObject(draw_dc, old_pen);
                        SelectObject(draw_dc, old_br);
                    } else if item.focused && active_focus {
                        let old_pen = SelectObject(draw_dc, HGDIOBJ(self.res.pen_sel_focus.0));
                        let old_br = SelectObject(draw_dc, HGDIOBJ(self.res.brush_page.0));
                        let _ = RoundRect(
                            draw_dc, rc.left, rc.top, rc.right, rc.bottom, radius, radius,
                        );
                        SelectObject(draw_dc, old_pen);
                        SelectObject(draw_dc, old_br);
                    }

                    let ink = |normal: COLORREF| {
                        if item.selected {
                            self.res.palette.on_highlight(normal)
                        } else {
                            normal
                        }
                    };

                    // Icon
                    if !item.icon.0.is_null() {
                        let ix = rc.left + icon_pad_l;
                        let iy = rc.top + ((rc.bottom - rc.top) - icon_size) / 2;
                        let _ = DrawIconEx(
                            draw_dc, ix, iy, item.icon, icon_size, icon_size, 0, None, DI_NORMAL,
                        );
                    }

                    let show_eject = item.ejectable && (is_hovered || item.selected);
                    let col_left = rc.left + icon_pad_l + icon_size + text_gap;
                    let col_right = rc.right - pad_r;
                    let title_right = if show_eject {
                        (col_right - scale_dip(20, self.dpi)).max(col_left + 16)
                    } else {
                        col_right
                    };

                    // Line 1: Drive title
                    let old_font = SelectObject(draw_dc, HGDIOBJ(self.res.font_secondary.0));
                    SetTextColor(draw_dc, ink(self.res.palette.text));
                    let mut title_rc = RECT {
                        left: col_left,
                        top: rc.top + scale_dip(3, self.dpi),
                        right: title_right,
                        bottom: rc.top + scale_dip(20, self.dpi),
                    };
                    let mut title_w: Vec<u16> = item.title.encode_utf16().collect();
                    let _ = DrawTextW(
                        draw_dc,
                        &mut title_w,
                        &mut title_rc,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                    );

                    // Line 2 & 3: Usage bar + capacity subtitle, or drive kind fallback
                    if let Some(ratio) = item.used_fraction {
                        let bar_rc = RECT {
                            left: col_left,
                            top: rc.top + scale_dip(22, self.dpi),
                            right: col_right,
                            bottom: (rc.top + scale_dip(34, self.dpi))
                                .max(rc.top + scale_dip(22, self.dpi) + 6),
                        };
                        let inner_rc = RECT {
                            left: bar_rc.left + 1,
                            top: bar_rc.top + 1,
                            right: bar_rc.right - 1,
                            bottom: bar_rc.bottom - 1,
                        };
                        FillRect(draw_dc, &inner_rc, self.res.brush_bar_track);
                        let inner_w = (inner_rc.right - inner_rc.left).max(0);
                        let clamped = ratio.clamp(0.0, 1.0);
                        let mut fill_w = ((inner_w as f64) * clamped).round() as i32;
                        if clamped > 0.0 && fill_w == 0 && inner_w > 0 {
                            fill_w = 1;
                        }
                        fill_w = fill_w.clamp(0, inner_w);
                        if fill_w > 0 {
                            let fill_rc = RECT {
                                left: inner_rc.left,
                                top: inner_rc.top,
                                right: inner_rc.left + fill_w,
                                bottom: inner_rc.bottom,
                            };
                            let fill_brush = if clamped >= 0.90 {
                                self.res.brush_bar_red
                            } else {
                                self.res.brush_bar_blue
                            };
                            FillRect(draw_dc, &fill_rc, fill_brush);
                        }
                        let _ = FrameRect(draw_dc, &bar_rc, self.res.brush_bar_border);

                        if !item.subtitle.is_empty() {
                            SetTextColor(draw_dc, ink(self.res.palette.secondary));
                            let mut sub_rc = RECT {
                                left: col_left,
                                top: rc.top + scale_dip(36, self.dpi),
                                right: col_right,
                                bottom: rc.top + scale_dip(52, self.dpi),
                            };
                            let mut sub_w: Vec<u16> = item.subtitle.encode_utf16().collect();
                            let _ = DrawTextW(
                                draw_dc,
                                &mut sub_w,
                                &mut sub_rc,
                                DT_LEFT
                                    | DT_VCENTER
                                    | DT_SINGLELINE
                                    | DT_END_ELLIPSIS
                                    | DT_NOPREFIX,
                            );
                        }
                    } else if !item.subtitle.is_empty() {
                        SetTextColor(draw_dc, ink(self.res.palette.secondary));
                        let mut sub_rc = RECT {
                            left: col_left,
                            top: rc.top + scale_dip(22, self.dpi),
                            right: col_right,
                            bottom: rc.top + scale_dip(38, self.dpi),
                        };
                        let mut sub_w: Vec<u16> = item.subtitle.encode_utf16().collect();
                        let _ = DrawTextW(
                            draw_dc,
                            &mut sub_w,
                            &mut sub_rc,
                            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                        );
                    }

                    // Eject icon
                    if show_eject {
                        let ej_rc = eject_tile_rect(&rc, self.dpi);
                        SelectObject(draw_dc, HGDIOBJ(self.res.font_icon.0));
                        SetTextColor(draw_dc, ink(self.res.palette.warm_accent));
                        let mut ej_buf = [0xE8FBu16];
                        let mut ej_draw = ej_rc;
                        let _ = DrawTextW(
                            draw_dc,
                            &mut ej_buf,
                            &mut ej_draw,
                            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                        );
                    }

                    SelectObject(draw_dc, old_font);
                }
            }

            if !mem_dc.is_invalid() && !bmp.is_invalid() {
                let _ = BitBlt(hdc, 0, 0, w, h, Some(mem_dc), 0, 0, SRCCOPY);
                SelectObject(mem_dc, old_bmp);
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(mem_dc);
            } else {
                if !bmp.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(bmp.0));
                }
                if !mem_dc.is_invalid() {
                    let _ = DeleteDC(mem_dc);
                }
            }
        }
    }
}

pub struct ThisPcView {
    pub hwnd: HWND,
    inner: Rc<RefCell<ThisPcInner>>,
}

impl ThisPcView {
    pub fn create(parent: HWND, hinst: HINSTANCE, palette: Palette, dpi: u32) -> Self {
        register_this_pc_class(hinst);
        let inner = Rc::new(RefCell::new(ThisPcInner {
            hwnd: HWND::default(),
            parent,
            items: Vec::new(),
            collapsed: false,
            scroll_y: 0,
            dpi,
            res: ThisPcPaintResources::new(palette, dpi),
            window_active: true,
            has_focus: false,
            hover: None,
            tracking_leave: false,
        }));
        let cls: Vec<u16> = "LcThisPcView\0".encode_utf16().collect();
        let raw_ptr = Rc::into_raw(Rc::clone(&inner)) as *mut std::ffi::c_void;
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(cls.as_ptr()),
                PCWSTR::null(),
                WS_CHILD | WS_TABSTOP | WS_CLIPSIBLINGS | WS_VSCROLL,
                0,
                0,
                100,
                100,
                Some(parent),
                None,
                Some(hinst),
                Some(raw_ptr),
            )
            .expect("CreateWindowExW LcThisPcView")
        };
        inner.borrow_mut().hwnd = hwnd;
        Self { hwnd, inner }
    }

    pub fn set_items(&self, items: Vec<ThisPcDriveItem>) {
        let mut inner = self.inner.borrow_mut();
        inner.items = items;
        inner.update_scrollbar();
        inner.sync_accessible_name();
        inner.repaint();
    }

    pub fn apply_theme(&self, palette: Palette, dpi: u32) {
        let mut inner = self.inner.borrow_mut();
        inner.dpi = dpi;
        inner.res = ThisPcPaintResources::new(palette, dpi);
        inner.update_scrollbar();
        inner.repaint();
    }

    pub fn set_window_active(&self, active: bool) {
        let mut inner = self.inner.borrow_mut();
        if inner.window_active != active {
            inner.window_active = active;
            inner.repaint();
        }
    }

    pub fn item_at_idx(&self, idx: usize) -> Option<ThisPcDriveItem> {
        self.inner.borrow().items.get(idx).cloned()
    }

    pub fn scroll_to_top(&self) {
        let mut inner = self.inner.borrow_mut();
        if inner.scroll_y != 0 {
            inner.scroll_y = 0;
            inner.update_scrollbar();
            inner.repaint();
        }
    }

    /// Resolve the drive root under client coordinates `(x, y)` (for drag-and-drop onto drive tiles).
    pub fn drive_root_at_client_pt(&self, x: i32, y: i32) -> Option<WidePath> {
        let inner = self.inner.borrow();
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        let layout = compute_grid_layout(
            (rc.right - rc.left).max(1),
            inner.items.len(),
            inner.collapsed,
            inner.dpi,
        );
        match hit_test_grid(
            &layout,
            &inner.items,
            inner.collapsed,
            inner.scroll_y,
            x,
            y,
            inner.dpi,
            None,
        ) {
            ThisPcHit::Tile(idx) | ThisPcHit::TileEject(idx) => {
                inner.items.get(idx).map(|it| it.root.clone())
            }
            _ => None,
        }
    }
}

fn register_this_pc_class(hinst: HINSTANCE) {
    static REG: Once = Once::new();
    REG.call_once(|| {
        let cls: Vec<u16> = "LcThisPcView\0".encode_utf16().collect();
        unsafe {
            let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
                lpfnWndProc: Some(this_pc_wnd_proc),
                hInstance: hinst,
                hCursor: cursor,
                lpszClassName: PCWSTR(cls.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);
        }
    });
}

fn key_down(vk: i32) -> bool {
    unsafe { (GetKeyState(vk) as u16 & 0x8000) != 0 }
}

unsafe extern "system" fn this_pc_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<ThisPcInner> };
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    if msg == WM_NCDESTROY {
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Rc::from_raw(ptr));
        }
        return LRESULT(0);
    }

    let inner_cell = unsafe { &*ptr };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_GETDLGCODE => LRESULT(DLGC_WANTARROWS_VAL | DLGC_WANTCHARS_VAL),
        WM_SETCURSOR => {
            unsafe {
                if let Ok(cur) = LoadCursorW(None, IDC_ARROW) {
                    SetCursor(Some(cur));
                }
            }
            LRESULT(1)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            if let Ok(inner) = inner_cell.try_borrow() {
                inner.paint(hdc);
            }
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_SIZE => {
            if let Ok(mut inner) = inner_cell.try_borrow_mut() {
                inner.update_scrollbar();
                inner.repaint();
            }
            LRESULT(0)
        }
        WM_SETFOCUS => {
            if let Ok(mut inner) = inner_cell.try_borrow_mut() {
                inner.has_focus = true;
                inner.sync_accessible_name();
                inner.repaint();
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            if let Ok(mut inner) = inner_cell.try_borrow_mut() {
                inner.has_focus = false;
                inner.repaint();
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if let Ok(mut inner) = inner_cell.try_borrow_mut() {
                if !inner.tracking_leave {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                    inner.tracking_leave = true;
                }
                let layout = inner.layout();
                let hover_tile = inner.hover_tile_idx();
                let hit = hit_test_grid(
                    &layout,
                    &inner.items,
                    inner.collapsed,
                    inner.scroll_y,
                    x,
                    y,
                    inner.dpi,
                    hover_tile,
                );
                let new_hover = if hit == ThisPcHit::Empty {
                    None
                } else {
                    Some(hit)
                };
                if inner.hover != new_hover {
                    inner.hover = new_hover;
                    inner.repaint();
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE_MSG => {
            if let Ok(mut inner) = inner_cell.try_borrow_mut() {
                inner.tracking_leave = false;
                if inner.hover.is_some() {
                    inner.hover = None;
                    inner.repaint();
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            unsafe {
                let _ = SetFocus(Some(hwnd));
            }
            if let Ok(mut inner) = inner_cell.try_borrow_mut() {
                let layout = inner.layout();
                let hover_tile = inner.hover_tile_idx();
                let hit = hit_test_grid(
                    &layout,
                    &inner.items,
                    inner.collapsed,
                    inner.scroll_y,
                    x,
                    y,
                    inner.dpi,
                    hover_tile,
                );
                match hit {
                    ThisPcHit::Header => {
                        inner.collapsed = !inner.collapsed;
                        inner.update_scrollbar();
                        inner.repaint();
                    }
                    ThisPcHit::TileEject(idx) => {
                        inner.notify_parent(THIS_PC_ACT_EJECT, idx as isize);
                    }
                    ThisPcHit::Tile(idx) => {
                        let ctrl = key_down(VK_CONTROL.0 as i32);
                        let shift = key_down(VK_SHIFT.0 as i32);
                        let act = if shift {
                            THIS_PC_ACT_RANGE_SELECT
                        } else if ctrl {
                            THIS_PC_ACT_TOGGLE_SELECT
                        } else {
                            THIS_PC_ACT_SELECT_SINGLE
                        };
                        inner.notify_parent(act, idx as isize);
                    }
                    ThisPcHit::Empty => {
                        inner.notify_parent(THIS_PC_ACT_CLEAR_SELECT, -1);
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if let Ok(mut inner) = inner_cell.try_borrow_mut() {
                let layout = inner.layout();
                let hover_tile = inner.hover_tile_idx();
                let hit = hit_test_grid(
                    &layout,
                    &inner.items,
                    inner.collapsed,
                    inner.scroll_y,
                    x,
                    y,
                    inner.dpi,
                    hover_tile,
                );
                match hit {
                    ThisPcHit::Header => {
                        inner.collapsed = !inner.collapsed;
                        inner.update_scrollbar();
                        inner.repaint();
                    }
                    ThisPcHit::Tile(idx) => {
                        inner.notify_parent(THIS_PC_ACT_ACTIVATE, idx as isize);
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_MBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if let Ok(inner) = inner_cell.try_borrow() {
                let layout = inner.layout();
                let hover_tile = inner.hover_tile_idx();
                let hit = hit_test_grid(
                    &layout,
                    &inner.items,
                    inner.collapsed,
                    inner.scroll_y,
                    x,
                    y,
                    inner.dpi,
                    hover_tile,
                );
                if let ThisPcHit::Tile(idx) = hit {
                    inner.notify_parent(THIS_PC_ACT_MIDDLE_OPEN, idx as isize);
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            unsafe {
                let _ = SetFocus(Some(hwnd));
            }
            let sync_msg = if let Ok(inner) = inner_cell.try_borrow() {
                let layout = inner.layout();
                let hover_tile = inner.hover_tile_idx();
                let hit = hit_test_grid(
                    &layout,
                    &inner.items,
                    inner.collapsed,
                    inner.scroll_y,
                    x,
                    y,
                    inner.dpi,
                    hover_tile,
                );
                match hit {
                    ThisPcHit::Tile(idx) | ThisPcHit::TileEject(idx) => {
                        Some((inner.parent, THIS_PC_ACT_CONTEXT_SELECT, idx as isize))
                    }
                    ThisPcHit::Empty | ThisPcHit::Header => {
                        Some((inner.parent, THIS_PC_ACT_CLEAR_SELECT, -1))
                    }
                }
            } else {
                None
            };
            if let Some((parent, action, idx)) = sync_msg {
                unsafe {
                    let _ = SendMessageW(
                        parent,
                        WM_APP_THIS_PC,
                        Some(WPARAM(action)),
                        Some(LPARAM(idx)),
                    );
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as i32;
            if let Ok(mut inner) = inner_cell.try_borrow_mut() {
                let step = scale_dip(36, inner.dpi);
                inner.scroll_y -= (delta * step) / 120;
                inner.update_scrollbar();
                inner.repaint();
            }
            LRESULT(0)
        }
        WM_VSCROLL => {
            let code = (wparam.0 & 0xFFFF) as u32;
            if let Ok(mut inner) = inner_cell.try_borrow_mut() {
                let (_, view_h) = inner.client_size();
                let line = scale_dip(36, inner.dpi);
                let page = (view_h - line).max(line);
                if code == SB_LINEUP.0 as u32 {
                    inner.scroll_y -= line;
                } else if code == SB_LINEDOWN.0 as u32 {
                    inner.scroll_y += line;
                } else if code == SB_PAGEUP.0 as u32 {
                    inner.scroll_y -= page;
                } else if code == SB_PAGEDOWN.0 as u32 {
                    inner.scroll_y += page;
                } else if code == SB_TOP.0 as u32 {
                    inner.scroll_y = 0;
                } else if code == SB_BOTTOM.0 as u32 {
                    inner.scroll_y = i32::MAX / 2;
                } else if code == SB_THUMBTRACK.0 as u32 {
                    let mut si = SCROLLINFO {
                        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
                        fMask: SIF_ALL,
                        ..Default::default()
                    };
                    if unsafe { GetScrollInfo(hwnd, SB_VERT, &mut si) }.is_ok() {
                        inner.scroll_y = si.nTrackPos;
                    }
                }
                inner.update_scrollbar();
                inner.repaint();
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = (wparam.0 & 0xFFFF) as u16;
            let ctrl = key_down(VK_CONTROL.0 as i32);
            let shift = key_down(VK_SHIFT.0 as i32);
            if let Ok(mut inner) = inner_cell.try_borrow_mut() {
                let n = inner.items.len();
                if n == 0 {
                    return LRESULT(0);
                }
                if ctrl && vk == b'A' as u16 {
                    inner.notify_parent(THIS_PC_ACT_SELECT_ALL, -1);
                    return LRESULT(0);
                }
                if vk == VK_RETURN.0 {
                    if let Some(cur) = inner.focused_item_idx() {
                        inner.notify_parent(THIS_PC_ACT_ACTIVATE, cur as isize);
                    }
                    return LRESULT(0);
                }
                if vk == VK_SPACE.0 {
                    if let Some(cur) = inner.focused_item_idx() {
                        let act = if ctrl {
                            THIS_PC_ACT_TOGGLE_SELECT
                        } else {
                            THIS_PC_ACT_SELECT_SINGLE
                        };
                        inner.notify_parent(act, cur as isize);
                    }
                    return LRESULT(0);
                }

                let cols = inner.layout().cols.max(1);
                let cur = inner.focused_item_idx();
                let next = match vk {
                    x if x == VK_LEFT.0 => Some(cur.map(|c| c.saturating_sub(1)).unwrap_or(0)),
                    x if x == VK_RIGHT.0 => Some(cur.map(|c| (c + 1).min(n - 1)).unwrap_or(0)),
                    x if x == VK_UP.0 => Some(cur.map(|c| c.saturating_sub(cols)).unwrap_or(0)),
                    x if x == VK_DOWN.0 => Some(cur.map(|c| (c + cols).min(n - 1)).unwrap_or(0)),
                    x if x == VK_HOME.0 => Some(0),
                    x if x == VK_END.0 => Some(n - 1),
                    _ => None,
                };
                if let Some(target) = next {
                    inner.ensure_tile_visible(target);
                    let act = if shift {
                        THIS_PC_ACT_EXTEND_FOCUS
                    } else if ctrl {
                        THIS_PC_ACT_MOVE_FOCUS
                    } else {
                        THIS_PC_ACT_SELECT_SINGLE
                    };
                    inner.notify_parent(act, target as isize);
                    return LRESULT(0);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CHAR => {
            if let Some(ch) = char::from_u32((wparam.0 & 0xFFFF) as u32)
                && !ch.is_control()
                && let Ok(mut inner) = inner_cell.try_borrow_mut()
                && !inner.items.is_empty()
            {
                let needle = ch.to_ascii_lowercase();
                let start = inner
                    .focused_item_idx()
                    .map(|i| (i + 1) % inner.items.len())
                    .unwrap_or(0);
                let n = inner.items.len();
                let mut found = None;
                for offset in 0..n {
                    let idx = (start + offset) % n;
                    let it = &inner.items[idx];
                    if it.letter.to_ascii_lowercase() == needle
                        || it
                            .title
                            .chars()
                            .next()
                            .is_some_and(|c| c.to_ascii_lowercase() == needle)
                    {
                        found = Some(idx);
                        break;
                    }
                }
                if let Some(target) = found {
                    inner.ensure_tile_visible(target);
                    inner.notify_parent(THIS_PC_ACT_SELECT_SINGLE, target as isize);
                    return LRESULT(0);
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_item(letter: char, ejectable: bool, selected: bool) -> ThisPcDriveItem {
        ThisPcDriveItem {
            root: WidePath::from_str_lossless(&format!("{letter}:\\")),
            letter,
            title: format!("Drive ({letter}:)"),
            subtitle: "100 GB free of 500 GB".to_string(),
            used_fraction: Some(0.8),
            icon: HICON::default(),
            ejectable,
            selected,
            focused: selected,
        }
    }

    #[test]
    fn grid_layout_wraps_columns_and_scales_with_dpi() {
        let lay_96 = compute_grid_layout(800, 7, false, 96);
        assert_eq!(lay_96.cols, 3);
        assert_eq!(lay_96.tile_w, 244);
        assert_eq!(lay_96.tile_h, 54);
        assert_eq!(lay_96.col_gap, 8);
        assert_eq!(lay_96.row_gap, 4);
        assert_eq!(lay_96.header_rect.left, 12);
        assert_eq!(lay_96.header_rect.top, 10);
        assert_eq!(lay_96.grid_left, 16);
        assert_eq!(lay_96.grid_top, 42);

        // 7 items across 3 columns = 3 rows
        let expected_h = 42 + 3 * 54 + 2 * 4 + 16;
        assert_eq!(lay_96.content_h, expected_h);

        let r0 = tile_rect(&lay_96, 0, 0);
        let r1 = tile_rect(&lay_96, 1, 0);
        let r3 = tile_rect(&lay_96, 3, 0);
        assert_eq!(r0.left, 16);
        assert_eq!(r1.left - r0.right, 8);
        assert_eq!(r3.top - r0.bottom, 4);

        let lay_collapsed = compute_grid_layout(800, 7, true, 96);
        assert_eq!(lay_collapsed.content_h, 10 + 24 + 16);

        let lay_192 = compute_grid_layout(1600, 7, false, 192);
        assert_eq!(lay_192.cols, 3);
        assert_eq!(lay_192.tile_w, 488);
        assert_eq!(lay_192.tile_h, 108);
    }

    #[test]
    fn hit_test_identifies_header_tile_eject_and_empty() {
        let items = vec![dummy_item('C', false, false), dummy_item('E', true, true)];
        let lay = compute_grid_layout(800, items.len(), false, 96);
        assert_eq!(
            hit_test_grid(&lay, &items, false, 0, 20, 18, 96, None),
            ThisPcHit::Header
        );
        let t0 = tile_rect(&lay, 0, 0);
        assert_eq!(
            hit_test_grid(&lay, &items, false, 0, t0.left + 10, t0.top + 10, 96, None),
            ThisPcHit::Tile(0)
        );
        let t1 = tile_rect(&lay, 1, 0);
        let ej1 = eject_tile_rect(&t1, 96);
        assert_eq!(
            hit_test_grid(&lay, &items, false, 0, ej1.left + 4, ej1.top + 4, 96, None),
            ThisPcHit::TileEject(1)
        );
        assert_eq!(
            hit_test_grid(&lay, &items, false, 0, 780, 400, 96, None),
            ThisPcHit::Empty
        );
        assert_eq!(
            hit_test_grid(&lay, &items, true, 0, t0.left + 10, t0.top + 10, 96, None),
            ThisPcHit::Empty
        );
    }

    #[test]
    fn narrow_high_dpi_grid_stays_within_client_bounds_and_formats_accessible_names() {
        let lay_narrow = compute_grid_layout(200, 3, false, 192);
        assert_eq!(lay_narrow.cols, 1);
        let r0 = tile_rect(&lay_narrow, 0, 0);
        assert!(
            r0.right <= 200,
            "narrow 200% DPI tile must not overflow client width"
        );
        assert!(lay_narrow.header_rect.right <= 200);

        let item = dummy_item('E', true, true);
        let label = format_drive_accessible_name(&item, 1, 3);
        assert!(label.contains("Drive (E:)"));
        assert!(label.contains("selected"));
        assert!(label.contains("ejectable"));
        assert!(label.ends_with("(2 of 3)"));
    }
}
