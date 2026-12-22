use crate::settings::center_and_clamp_dialog;
use crate::ui::accessibility::{announce, spoken_text};
use crate::ui::dpi::DpiMetrics;
use crate::ui::theme::{
    ThemeKind, ThemeResources, apply_control_theme, apply_immersive_dark_titlebar, make_font,
    read_text_scale_factor,
};
use std::cell::{Cell, RefCell};
use std::sync::Once;
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, CreateSolidBrush,
    DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_PATH_ELLIPSIS, DT_SINGLELINE, DT_VCENTER,
    DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, FrameRect, GetMonitorInfoW,
    GetTextExtentPoint32W, HBRUSH, HDC, HFONT, HGDIOBJ, HPEN, InvalidateRect,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, PAINTSTRUCT, PS_SOLID, RoundRect,
    SRCCOPY, SelectObject, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetKeyState, IsWindowEnabled, SetFocus, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_NEXT,
    VK_PRIOR, VK_RETURN, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, EN_CHANGE, ES_AUTOHSCROLL, GWLP_USERDATA, GetClientRect, GetMessageW,
    GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, HMENU, IDC_ARROW,
    IsChild, IsIconic, IsWindow, LoadCursorW, MSG, PostQuitMessage, RegisterClassExW,
    SW_SHOWNORMAL, SendMessageW, SetCursor, SetForegroundWindow, SetWindowLongPtrW, ShowWindow,
    TranslateMessage, WM_CHAR, WM_CLOSE, WM_COMMAND, WM_CTLCOLOREDIT, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_QUIT,
    WM_SETCURSOR, WM_SETFONT, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_EX_DLGMODALFRAME,
    WS_POPUP, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::PCWSTR;

const PICKER_CLASS_NAME: &str = "LightCommanderFolderPicker";
const IDC_PICKER_EDIT: usize = 4101;
const EM_SETSEL_MSG: u32 = 0x00B1;
const EM_SETCUEBANNER_MSG: u32 = 0x1501;
const DEFAULT_VISIBLE_ROWS: usize = 8;

#[allow(clippy::enum_variant_names)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerDialogMode {
    GoTo,
    MoveTo { count: usize },
    CopyTo { count: usize },
    CommandPalette,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickerDisplayItem {
    pub id: usize,
    pub title: String,
    pub subtitle: String,
    pub badge: String,
    pub path_display: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PickerSelection {
    pub item_id: usize,
    pub open_in_new_tab: bool,
}

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn header_text(mode: PickerDialogMode) -> String {
    match mode {
        PickerDialogMode::GoTo => "Go to folder".to_string(),
        PickerDialogMode::MoveTo { count } => {
            if count == 1 {
                "Move 1 item to...".to_string()
            } else {
                format!("Move {count} items to...")
            }
        }
        PickerDialogMode::CopyTo { count } => {
            if count == 1 {
                "Copy 1 item to...".to_string()
            } else {
                format!("Copy {count} items to...")
            }
        }
        PickerDialogMode::CommandPalette => "Commands & shortcuts".to_string(),
    }
}

/// What the text box asks for.
fn query_cue_text(mode: PickerDialogMode) -> &'static str {
    match mode {
        PickerDialogMode::CommandPalette => "Type a command or shortcut…",
        _ => "Type folder name or paste a path…",
    }
}

/// Shown when nothing matches: a headline and a hint.
fn no_match_text(mode: PickerDialogMode) -> (&'static str, &'static str) {
    match mode {
        PickerDialogMode::CommandPalette => (
            "No matching commands",
            "Try another word or part of a shortcut",
        ),
        _ => (
            "No matching folders",
            "Try another name or paste a folder path",
        ),
    }
}

fn footer_hint_text(mode: PickerDialogMode) -> &'static str {
    match mode {
        PickerDialogMode::GoTo => {
            "Enter: Open   ·   Ctrl+Enter: New tab   ·   ↑↓ / PgUp / PgDn: Select   ·   Esc: Cancel"
        }
        PickerDialogMode::MoveTo { .. } => {
            "Enter: Move here   ·   ↑↓ / PgUp / PgDn: Select   ·   Esc: Cancel"
        }
        PickerDialogMode::CopyTo { .. } => {
            "Enter: Copy here   ·   ↑↓ / PgUp / PgDn: Select   ·   Esc: Cancel"
        }
        PickerDialogMode::CommandPalette => {
            "Enter: Run command   ·   ↑↓ / PgUp / PgDn: Select   ·   Esc: Close"
        }
    }
}

fn format_subtitle_path(item: &PickerDisplayItem) -> String {
    if !item.subtitle.is_empty() && !item.path_display.is_empty() {
        if item.subtitle == item.path_display {
            item.path_display.clone()
        } else {
            format!("{}  ·  {}", item.subtitle, item.path_display)
        }
    } else if !item.path_display.is_empty() {
        item.path_display.clone()
    } else {
        item.subtitle.clone()
    }
}

/// What a screen reader says for a row: everything that is shown in it.
fn row_accessible_name(item: &PickerDisplayItem) -> String {
    let path = if item.path_display == item.subtitle {
        ""
    } else {
        &item.path_display
    };
    spoken_text(&[&item.title, &item.subtitle, path, &item.badge])
}

fn reconcile_selection(
    prev_selected_id: Option<usize>,
    items: &[PickerDisplayItem],
) -> Option<usize> {
    if items.is_empty() {
        return None;
    }
    if let Some(prev_id) = prev_selected_id
        && let Some(pos) = items.iter().position(|it| it.id == prev_id)
    {
        return Some(pos);
    }
    Some(0)
}

fn move_selection(current: Option<usize>, len: usize, delta: isize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    match current {
        None => Some(if delta < 0 { len - 1 } else { 0 }),
        Some(idx) => {
            let max_idx = (len - 1) as isize;
            Some((idx as isize + delta).clamp(0, max_idx) as usize)
        }
    }
}

fn adjust_scroll_top(
    scroll_top: usize,
    selected: Option<usize>,
    visible_rows: usize,
    total: usize,
) -> usize {
    if total == 0 || visible_rows == 0 {
        return 0;
    }
    let max_scroll = total.saturating_sub(visible_rows);
    let mut top = scroll_top.min(max_scroll);
    if let Some(sel) = selected {
        if sel < top {
            top = sel;
        } else if sel >= top + visible_rows {
            top = sel + 1 - visible_rows;
        }
    }
    top.min(max_scroll)
}

fn confirm_selection(
    items: &[PickerDisplayItem],
    selected: Option<usize>,
    mode: PickerDialogMode,
    ctrl_held: bool,
) -> Option<PickerSelection> {
    let idx = selected?;
    let item = items.get(idx)?;
    Some(PickerSelection {
        item_id: item.id,
        open_in_new_tab: matches!(mode, PickerDialogMode::GoTo) && ctrl_held,
    })
}

#[derive(Clone, Copy)]
struct PickerLayout {
    width: i32,
    height: i32,
    pad_x: i32,
    header_rect: RECT,
    close_rect: RECT,
    input_box: RECT,
    edit_rect: RECT,
    divider_y: i32,
    list_rect: RECT,
    row_h: i32,
    visible_rows: usize,
    footer_rect: RECT,
}

impl PickerLayout {
    fn compute(dpi: &DpiMetrics, max_h: i32) -> Self {
        let width = dpi.scale(560);
        let pad_x = dpi.scale(16);
        let header_h = dpi.scale(42);
        let input_h = dpi.scale(34);
        let input_gap = dpi.scale(10);
        let row_h = dpi.scale(52);
        let list_pad_y = dpi.scale(6);
        let footer_h = dpi.scale(34);

        let overhead = header_h + input_h + input_gap + list_pad_y * 2 + footer_h;
        let avail_list_h = (max_h - overhead).max(row_h * 3);
        let visible_rows = (avail_list_h / row_h).clamp(3, DEFAULT_VISIBLE_ROWS as i32) as usize;
        let list_h = visible_rows as i32 * row_h;
        let height = overhead + list_h;

        let header_rect = RECT {
            left: pad_x,
            top: dpi.scale(4),
            right: width - pad_x,
            bottom: header_h,
        };
        let close_sz = dpi.scale(26);
        let close_rect = RECT {
            left: width - pad_x - close_sz,
            top: (header_h - close_sz) / 2 + dpi.scale(2),
            right: width - pad_x,
            bottom: (header_h - close_sz) / 2 + dpi.scale(2) + close_sz,
        };

        let input_top = header_h;
        let input_box = RECT {
            left: pad_x,
            top: input_top,
            right: width - pad_x,
            bottom: input_top + input_h,
        };
        let icon_w = dpi.scale(30);
        let edit_h = dpi.scale(22).min(input_h - dpi.scale(8));
        let edit_top = input_top + (input_h - edit_h) / 2 + dpi.scale(1);
        let edit_rect = RECT {
            left: input_box.left + icon_w + dpi.scale(4),
            top: edit_top,
            right: input_box.right - dpi.scale(10),
            bottom: edit_top + edit_h,
        };

        let divider_y = input_box.bottom + input_gap;
        let list_top = divider_y + 1 + list_pad_y;
        let list_rect = RECT {
            left: dpi.scale(8),
            top: list_top,
            right: width - dpi.scale(8),
            bottom: list_top + list_h,
        };

        let footer_rect = RECT {
            left: 0,
            top: height - footer_h,
            right: width,
            bottom: height,
        };

        Self {
            width,
            height,
            pad_x,
            header_rect,
            close_rect,
            input_box,
            edit_rect,
            divider_y,
            list_rect,
            row_h,
            visible_rows,
            footer_rect,
        }
    }

    fn hit_test_row(&self, x: i32, y: i32, scroll_top: usize, total: usize) -> Option<usize> {
        if x < self.list_rect.left
            || x >= self.list_rect.right
            || y < self.list_rect.top
            || y >= self.list_rect.bottom
        {
            return None;
        }
        let rel = ((y - self.list_rect.top) / self.row_h) as usize;
        if rel >= self.visible_rows {
            return None;
        }
        let idx = scroll_top + rel;
        if idx < total { Some(idx) } else { None }
    }
}

struct DialogGdi {
    brush_page: HBRUSH,
    brush_bar: HBRUSH,
    brush_input: HBRUSH,
    brush_sel: HBRUSH,
    brush_hover: HBRUSH,
    brush_badge: HBRUSH,
    brush_focus: HBRUSH,
    brush_divider: HBRUSH,
    pen_border: HPEN,
    pen_focus: HPEN,
    pen_badge: HPEN,
    font_header: HFONT,
    font_title: HFONT,
    font_sub: HFONT,
    font_badge: HFONT,
}

impl DialogGdi {
    fn new(theme: &ThemeResources, dpi: &DpiMetrics) -> Self {
        let p = &theme.palette;
        let text_scale = read_text_scale_factor();
        let sf = |dip: i32| -((dpi.scale(dip) * text_scale as i32 + 50) / 100).max(1);
        unsafe {
            Self {
                brush_page: CreateSolidBrush(p.page),
                brush_bar: CreateSolidBrush(p.bar),
                brush_input: CreateSolidBrush(p.input_bg),
                brush_sel: CreateSolidBrush(p.selection),
                brush_hover: CreateSolidBrush(p.inactive_selection),
                brush_badge: CreateSolidBrush(p.update_bg),
                brush_focus: CreateSolidBrush(p.on_highlight(p.focus)),
                brush_divider: CreateSolidBrush(p.divider),
                pen_border: CreatePen(PS_SOLID, 1, p.divider),
                pen_focus: CreatePen(PS_SOLID, 1, p.focus),
                pen_badge: CreatePen(PS_SOLID, 1, p.update_border),
                font_header: make_font("Segoe UI", sf(15), 600),
                font_title: make_font("Segoe UI", sf(14), 600),
                font_sub: make_font("Segoe UI", sf(12), 400),
                font_badge: make_font("Segoe UI", sf(11), 600),
            }
        }
    }
}

impl Drop for DialogGdi {
    fn drop(&mut self) {
        unsafe {
            for obj in [
                HGDIOBJ(self.brush_page.0),
                HGDIOBJ(self.brush_bar.0),
                HGDIOBJ(self.brush_input.0),
                HGDIOBJ(self.brush_sel.0),
                HGDIOBJ(self.brush_hover.0),
                HGDIOBJ(self.brush_badge.0),
                HGDIOBJ(self.brush_focus.0),
                HGDIOBJ(self.brush_divider.0),
                HGDIOBJ(self.pen_border.0),
                HGDIOBJ(self.pen_focus.0),
                HGDIOBJ(self.pen_badge.0),
                HGDIOBJ(self.font_header.0),
                HGDIOBJ(self.font_title.0),
                HGDIOBJ(self.font_sub.0),
                HGDIOBJ(self.font_badge.0),
            ] {
                if !obj.0.is_null() {
                    let _ = DeleteObject(obj);
                }
            }
        }
    }
}

struct PickerDialogState<'a> {
    mode: PickerDialogMode,
    theme: &'a ThemeResources,
    dpi: &'a DpiMetrics,
    gdi: &'a DialogGdi,
    layout: PickerLayout,
    dwm_rounded: bool,
    edit_hwnd: HWND,
    query_fn: &'a dyn Fn(&str) -> Vec<PickerDisplayItem>,
    items: RefCell<Vec<PickerDisplayItem>>,
    selected_index: Cell<Option<usize>>,
    scroll_top: Cell<usize>,
    hover_index: Cell<Option<usize>>,
    hover_close: Cell<bool>,
    pressed_row: Cell<Option<usize>>,
    pressed_close: Cell<bool>,
    last_mouse_pt: Cell<Option<POINT>>,
    done: Cell<bool>,
    selection: Cell<Option<PickerSelection>>,
}

impl<'a> PickerDialogState<'a> {
    fn selected_id(&self) -> Option<usize> {
        let items = self.items.borrow();
        self.selected_index
            .get()
            .and_then(|idx| items.get(idx))
            .map(|item| item.id)
    }

    /// Runs a keyboard action and speaks the selected row if the action changed it. The
    /// keyboard focus stays in the text box, so a screen reader does not notice by itself.
    fn announce_change(&self, dlg: HWND, action: impl FnOnce()) {
        let before = self.selected_id();
        action();
        if self.selected_id() == before {
            return;
        }
        announce(dlg, || {
            let items = self.items.borrow();
            match self.selected_index.get().and_then(|idx| items.get(idx)) {
                Some(item) => row_accessible_name(item),
                None => "No matches".to_string(),
            }
        });
    }

    fn refresh_query(&self, query: &str) {
        let next_items = (self.query_fn)(query);
        let next_sel = reconcile_selection(self.selected_id(), &next_items);
        let next_scroll = adjust_scroll_top(
            self.scroll_top.get(),
            next_sel,
            self.layout.visible_rows,
            next_items.len(),
        );
        *self.items.borrow_mut() = next_items;
        self.selected_index.set(next_sel);
        self.scroll_top.set(next_scroll);
        self.hover_index.set(None);
        self.pressed_row.set(None);
    }

    fn move_sel(&self, delta: isize) {
        let len = self.items.borrow().len();
        let next_sel = move_selection(self.selected_index.get(), len, delta);
        let next_scroll = adjust_scroll_top(
            self.scroll_top.get(),
            next_sel,
            self.layout.visible_rows,
            len,
        );
        self.selected_index.set(next_sel);
        self.scroll_top.set(next_scroll);
    }

    fn confirm_current(&self, ctrl_held: bool) {
        let items = self.items.borrow();
        if let Some(sel) =
            confirm_selection(&items, self.selected_index.get(), self.mode, ctrl_held)
        {
            self.selection.set(Some(sel));
            self.done.set(true);
        }
    }

    fn cancel(&self) {
        self.selection.set(None);
        self.done.set(true);
    }
}

fn ensure_picker_class(hinst: HINSTANCE) {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| {
        let cls = wide_z(PICKER_CLASS_NAME);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS | CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(picker_wnd_proc),
            hInstance: hinst,
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        unsafe {
            RegisterClassExW(&wc);
        }
    });
}

fn read_edit_text(hwnd: HWND) -> String {
    if hwnd.0.is_null() {
        return String::new();
    }
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if copied <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..copied as usize])
}

fn is_ctrl_down() -> bool {
    (unsafe { GetKeyState(VK_CONTROL.0 as i32) } as u16 & 0x8000) != 0
}

fn decode_client_pt(lparam: LPARAM) -> POINT {
    POINT {
        x: (lparam.0 & 0xFFFF) as i16 as i32,
        y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    }
}

fn pt_in_rect(pt: POINT, r: &RECT) -> bool {
    pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom
}

fn measure_text_width(hdc: HDC, font: HFONT, text: &str) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let w: Vec<u16> = text.encode_utf16().collect();
    let mut sz = SIZE::default();
    unsafe {
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let ok = GetTextExtentPoint32W(hdc, &w, &mut sz);
        let _ = SelectObject(hdc, old);
        if ok.as_bool() { sz.cx } else { 0 }
    }
}

fn draw_text_line(
    hdc: HDC,
    font: HFONT,
    color: COLORREF,
    rect: RECT,
    text: &str,
    flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    let mut r = rect;
    let mut w: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        SetTextColor(hdc, color);
        SetBkMode(hdc, TRANSPARENT);
        DrawTextW(hdc, &mut w, &mut r, flags | DT_SINGLELINE | DT_NOPREFIX);
        let _ = SelectObject(hdc, old);
    }
}

fn draw_glyph(hdc: HDC, font: HFONT, glyph: u16, rect: &RECT, color: COLORREF) {
    let mut r = *rect;
    let mut buf = [glyph];
    unsafe {
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        SetTextColor(hdc, color);
        SetBkMode(hdc, TRANSPARENT);
        DrawTextW(
            hdc,
            &mut buf,
            &mut r,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        let _ = SelectObject(hdc, old);
    }
}

unsafe extern "system" fn picker_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr =
        unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const PickerDialogState<'static>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &*ptr };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SETCURSOR => {
            unsafe {
                if let Ok(cur) = LoadCursorW(None, IDC_ARROW) {
                    SetCursor(Some(cur));
                }
            }
            LRESULT(1)
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wparam.0 as *mut _);
            unsafe {
                SetTextColor(hdc, state.theme.palette.text);
                SetBkColor(hdc, state.theme.palette.input_bg);
            }
            LRESULT(state.gdi.brush_input.0 as isize)
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if id == IDC_PICKER_EDIT && code == EN_CHANGE {
                let text = read_edit_text(state.edit_hwnd);
                state.announce_change(hwnd, || state.refresh_query(&text));
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_MOUSEMOVE => {
            let pt = decode_client_pt(lparam);
            if state.last_mouse_pt.get() == Some(pt) {
                return LRESULT(0);
            }
            state.last_mouse_pt.set(Some(pt));
            let next_close = pt_in_rect(pt, &state.layout.close_rect);
            let total = state.items.borrow().len();
            let next_row = state
                .layout
                .hit_test_row(pt.x, pt.y, state.scroll_top.get(), total);
            let mut changed =
                next_close != state.hover_close.get() || next_row != state.hover_index.get();
            state.hover_close.set(next_close);
            state.hover_index.set(next_row);
            if let Some(row_idx) = next_row
                && state.selected_index.get() != Some(row_idx)
            {
                state.selected_index.set(Some(row_idx));
                changed = true;
            }
            if changed {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let pt = decode_client_pt(lparam);
            if pt_in_rect(pt, &state.layout.close_rect) {
                state.pressed_close.set(true);
                state.pressed_row.set(None);
                return LRESULT(0);
            }
            state.pressed_close.set(false);
            let total = state.items.borrow().len();
            let hit = state
                .layout
                .hit_test_row(pt.x, pt.y, state.scroll_top.get(), total);
            state.pressed_row.set(hit);
            if let Some(idx) = hit {
                state.selected_index.set(Some(idx));
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let pt = decode_client_pt(lparam);
            if state.pressed_close.get() {
                state.pressed_close.set(false);
                if pt_in_rect(pt, &state.layout.close_rect) {
                    state.cancel();
                }
                return LRESULT(0);
            }
            let pressed = state.pressed_row.take();
            if let Some(pressed_idx) = pressed {
                let total = state.items.borrow().len();
                let hit = state
                    .layout
                    .hit_test_row(pt.x, pt.y, state.scroll_top.get(), total);
                if hit == Some(pressed_idx) {
                    state.selected_index.set(Some(pressed_idx));
                    state.confirm_current(is_ctrl_down());
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let pt = decode_client_pt(lparam);
            let total = state.items.borrow().len();
            if let Some(idx) = state
                .layout
                .hit_test_row(pt.x, pt.y, state.scroll_top.get(), total)
            {
                state.selected_index.set(Some(idx));
                state.confirm_current(is_ctrl_down());
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let total = state.items.borrow().len();
            let max_scroll = total.saturating_sub(state.layout.visible_rows);
            if max_scroll > 0 && delta != 0 {
                let step = if delta > 0 { -2isize } else { 2isize };
                let next_scroll =
                    (state.scroll_top.get() as isize + step).clamp(0, max_scroll as isize) as usize;
                if next_scroll != state.scroll_top.get() {
                    state.scroll_top.set(next_scroll);
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut rc);
            }
            let w_px = (rc.right - rc.left).max(1);
            let h_px = (rc.bottom - rc.top).max(1);
            let mem_dc = unsafe { CreateCompatibleDC(Some(hdc)) };
            let mem_bmp = unsafe { CreateCompatibleBitmap(hdc, w_px, h_px) };
            let old_bmp = unsafe { SelectObject(mem_dc, HGDIOBJ(mem_bmp.0)) };

            paint_picker(mem_dc, &rc, state);

            unsafe {
                let _ = BitBlt(hdc, 0, 0, w_px, h_px, Some(mem_dc), 0, 0, SRCCOPY);
                let _ = SelectObject(mem_dc, old_bmp);
                let _ = DeleteObject(HGDIOBJ(mem_bmp.0));
                let _ = DeleteDC(mem_dc);
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            state.cancel();
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn paint_picker(hdc: HDC, rc: &RECT, state: &PickerDialogState<'_>) {
    let p = &state.theme.palette;
    let d = state.dpi;
    let g = state.gdi;
    let lay = &state.layout;
    let is_hc = p.kind == ThemeKind::HighContrast;
    let items = state.items.borrow();

    unsafe {
        FillRect(hdc, rc, g.brush_page);
    }

    // 1. Header
    let mode_glyph = match state.mode {
        PickerDialogMode::GoTo => 0xE8B7,
        PickerDialogMode::MoveTo { .. } => 0xE8DE,
        PickerDialogMode::CopyTo { .. } => 0xE8C8,
        PickerDialogMode::CommandPalette => 0xE756,
    };
    let hdr_ico_rc = RECT {
        left: lay.header_rect.left,
        top: lay.header_rect.top,
        right: lay.header_rect.left + d.scale(24),
        bottom: lay.header_rect.bottom,
    };
    draw_glyph(hdc, state.theme.font_icon, mode_glyph, &hdr_ico_rc, p.focus);

    let count_text = match items.len() {
        0 => "0 matches".to_string(),
        1 => "1 match".to_string(),
        n => format!("{n} matches"),
    };
    let count_w = measure_text_width(hdc, g.font_sub, &count_text) + d.scale(10);
    let count_rc = RECT {
        left: lay.close_rect.left - d.scale(8) - count_w,
        top: lay.header_rect.top,
        right: lay.close_rect.left - d.scale(8),
        bottom: lay.header_rect.bottom,
    };
    draw_text_line(
        hdc,
        g.font_sub,
        p.secondary,
        count_rc,
        &count_text,
        DT_LEFT | DT_VCENTER,
    );

    let title_rc = RECT {
        left: hdr_ico_rc.right + d.scale(6),
        top: lay.header_rect.top,
        right: count_rc.left - d.scale(8),
        bottom: lay.header_rect.bottom,
    };
    draw_text_line(
        hdc,
        g.font_header,
        p.text,
        title_rc,
        &header_text(state.mode),
        DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
    );

    if state.hover_close.get() {
        unsafe {
            FillRect(hdc, &lay.close_rect, g.brush_hover);
        }
    }
    draw_glyph(
        hdc,
        state.theme.font_icon_sm,
        0xE711,
        &lay.close_rect,
        if state.hover_close.get() {
            p.on_highlight(p.text)
        } else {
            p.secondary
        },
    );

    // 2. Search input box
    unsafe {
        let old_b = SelectObject(hdc, HGDIOBJ(g.brush_input.0));
        let old_p = SelectObject(hdc, HGDIOBJ(g.pen_focus.0));
        let rad = d.scale(6);
        let _ = RoundRect(
            hdc,
            lay.input_box.left,
            lay.input_box.top,
            lay.input_box.right,
            lay.input_box.bottom,
            rad,
            rad,
        );
        let _ = SelectObject(hdc, old_b);
        let _ = SelectObject(hdc, old_p);
    }
    let search_ico_rc = RECT {
        left: lay.input_box.left + d.scale(8),
        top: lay.input_box.top,
        right: lay.input_box.left + d.scale(28),
        bottom: lay.input_box.bottom,
    };
    draw_glyph(hdc, state.theme.font_icon, 0xE721, &search_ico_rc, p.focus);

    // 3. Divider between input and list
    let div_rc = RECT {
        left: 0,
        top: lay.divider_y,
        right: lay.width,
        bottom: lay.divider_y + 1,
    };
    unsafe {
        FillRect(hdc, &div_rc, g.brush_divider);
    }

    // 4. Results list
    if items.is_empty() {
        let (headline, hint) = no_match_text(state.mode);
        let empty_title_rc = RECT {
            left: lay.list_rect.left + d.scale(16),
            top: lay.list_rect.top + d.scale(36),
            right: lay.list_rect.right - d.scale(16),
            bottom: lay.list_rect.top + d.scale(62),
        };
        draw_text_line(
            hdc,
            g.font_title,
            p.secondary,
            empty_title_rc,
            headline,
            DT_CENTER | DT_VCENTER,
        );
        let empty_sub_rc = RECT {
            left: lay.list_rect.left + d.scale(16),
            top: lay.list_rect.top + d.scale(64),
            right: lay.list_rect.right - d.scale(16),
            bottom: lay.list_rect.top + d.scale(86),
        };
        draw_text_line(
            hdc,
            g.font_sub,
            p.disabled,
            empty_sub_rc,
            hint,
            DT_CENTER | DT_VCENTER,
        );
    } else {
        let has_scroll = items.len() > lay.visible_rows;
        let sb_reserve = if has_scroll { d.scale(10) } else { 0 };
        let scroll_top = state.scroll_top.get();
        let selected_idx = state.selected_index.get();
        let hover_idx = state.hover_index.get();

        let end_idx = (scroll_top + lay.visible_rows).min(items.len());
        for (vis_idx, idx) in (scroll_top..end_idx).enumerate() {
            let item = &items[idx];
            let is_selected = selected_idx == Some(idx);
            let is_hovered = hover_idx == Some(idx);

            let row_rc = RECT {
                left: lay.list_rect.left,
                top: lay.list_rect.top + vis_idx as i32 * lay.row_h,
                right: lay.list_rect.right - sb_reserve,
                bottom: lay.list_rect.top + (vis_idx as i32 + 1) * lay.row_h,
            };

            if is_selected {
                let sel_rc = RECT {
                    left: row_rc.left + d.scale(2),
                    top: row_rc.top + d.scale(2),
                    right: row_rc.right - d.scale(2),
                    bottom: row_rc.bottom - d.scale(2),
                };
                unsafe {
                    FillRect(hdc, &sel_rc, g.brush_sel);
                }
                let bar_rc = RECT {
                    left: sel_rc.left,
                    top: sel_rc.top + d.scale(6),
                    right: sel_rc.left + d.scale(3).max(2),
                    bottom: sel_rc.bottom - d.scale(6),
                };
                unsafe {
                    FillRect(hdc, &bar_rc, g.brush_focus);
                }
            } else if is_hovered {
                let hov_rc = RECT {
                    left: row_rc.left + d.scale(2),
                    top: row_rc.top + d.scale(2),
                    right: row_rc.right - d.scale(2),
                    bottom: row_rc.bottom - d.scale(2),
                };
                unsafe {
                    if is_hc {
                        // The selected row is the filled one.
                        FrameRect(hdc, &hov_rc, g.brush_divider);
                    } else {
                        FillRect(hdc, &hov_rc, g.brush_hover);
                    }
                }
            }

            let title_color = if is_hc && is_selected {
                p.selection_text
            } else {
                p.text
            };
            let sub_color = if is_hc && is_selected {
                p.selection_text
            } else {
                p.secondary
            };
            let ico_color = if is_hc && is_selected {
                p.selection_text
            } else {
                p.folder_top
            };

            let ico_rc = RECT {
                left: row_rc.left + d.scale(10),
                top: row_rc.top + d.scale(4),
                right: row_rc.left + d.scale(34),
                bottom: row_rc.top + d.scale(30),
            };
            draw_glyph(hdc, state.theme.font_icon, 0xE8B7, &ico_rc, ico_color);

            let mut title_right = row_rc.right - d.scale(12);
            if !item.badge.is_empty() {
                let badge_text_w = measure_text_width(hdc, g.font_badge, &item.badge);
                let pill_w = (badge_text_w + d.scale(14)).clamp(d.scale(44), d.scale(128));
                let pill_h = d.scale(20);
                let pill_rc = RECT {
                    left: row_rc.right - d.scale(12) - pill_w,
                    top: row_rc.top + d.scale(6),
                    right: row_rc.right - d.scale(12),
                    bottom: row_rc.top + d.scale(6) + pill_h,
                };
                title_right = pill_rc.left - d.scale(8);

                unsafe {
                    let bg = if is_hc && is_selected {
                        g.brush_page
                    } else {
                        g.brush_badge
                    };
                    let old_b = SelectObject(hdc, HGDIOBJ(bg.0));
                    let old_p = SelectObject(hdc, HGDIOBJ(g.pen_badge.0));
                    let rad = d.scale(4);
                    let _ = RoundRect(
                        hdc,
                        pill_rc.left,
                        pill_rc.top,
                        pill_rc.right,
                        pill_rc.bottom,
                        rad,
                        rad,
                    );
                    let _ = SelectObject(hdc, old_b);
                    let _ = SelectObject(hdc, old_p);
                }
                draw_text_line(
                    hdc,
                    g.font_badge,
                    if is_hc && is_selected {
                        p.text
                    } else {
                        p.focus
                    },
                    pill_rc,
                    &item.badge,
                    DT_CENTER | DT_VCENTER | DT_END_ELLIPSIS,
                );
            }

            let title_rc = RECT {
                left: row_rc.left + d.scale(38),
                top: row_rc.top + d.scale(5),
                right: title_right.max(row_rc.left + d.scale(80)),
                bottom: row_rc.top + d.scale(26),
            };
            draw_text_line(
                hdc,
                g.font_title,
                title_color,
                title_rc,
                &item.title,
                DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
            );

            let sub_text = format_subtitle_path(item);
            if !sub_text.is_empty() {
                let sub_rc = RECT {
                    left: row_rc.left + d.scale(38),
                    top: row_rc.top + d.scale(26),
                    right: row_rc.right - d.scale(12),
                    bottom: row_rc.top + d.scale(46),
                };
                draw_text_line(
                    hdc,
                    g.font_sub,
                    sub_color,
                    sub_rc,
                    &sub_text,
                    DT_LEFT | DT_VCENTER | DT_PATH_ELLIPSIS,
                );
            }
        }

        if has_scroll {
            let track_h = lay.list_rect.bottom - lay.list_rect.top;
            let thumb_h = ((lay.visible_rows as i32 * track_h) / items.len() as i32)
                .max(d.scale(24))
                .min(track_h);
            let max_scroll = (items.len() - lay.visible_rows).max(1);
            let thumb_y =
                lay.list_rect.top + ((scroll_top as i32 * (track_h - thumb_h)) / max_scroll as i32);
            let thumb_rc = RECT {
                left: lay.list_rect.right - d.scale(5),
                top: thumb_y + d.scale(2),
                right: lay.list_rect.right - d.scale(1),
                bottom: thumb_y + thumb_h - d.scale(2),
            };
            unsafe {
                FillRect(hdc, &thumb_rc, g.brush_divider);
            }
        }
    }

    // 5. Footer
    unsafe {
        FillRect(hdc, &lay.footer_rect, g.brush_bar);
    }
    let foot_div = RECT {
        left: 0,
        top: lay.footer_rect.top,
        right: lay.width,
        bottom: lay.footer_rect.top + 1,
    };
    unsafe {
        FillRect(hdc, &foot_div, g.brush_divider);
    }
    let foot_text_rc = RECT {
        left: lay.pad_x,
        top: lay.footer_rect.top + 1,
        right: lay.width - lay.pad_x,
        bottom: lay.footer_rect.bottom,
    };
    draw_text_line(
        hdc,
        g.font_sub,
        p.secondary,
        foot_text_rc,
        footer_hint_text(state.mode),
        DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
    );

    if !state.dwm_rounded {
        unsafe {
            FrameRect(hdc, rc, g.brush_divider);
        }
    }
}

pub fn show_folder_picker<F>(
    owner: HWND,
    theme: &ThemeResources,
    dpi: &DpiMetrics,
    mode: PickerDialogMode,
    query_fn: F,
) -> Option<PickerSelection>
where
    F: Fn(&str) -> Vec<PickerDisplayItem>,
{
    let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
    ensure_picker_class(hinst);

    let owner_valid = !owner.0.is_null() && unsafe { IsWindow(Some(owner)).as_bool() };
    let owner_usable = owner_valid && unsafe { !IsIconic(owner).as_bool() };
    let mut owner_rect = RECT {
        left: 0,
        top: 0,
        right: 1280,
        bottom: 800,
    };
    if owner_usable {
        unsafe {
            let _ = GetWindowRect(owner, &mut owner_rect);
        }
    }
    let monitor = unsafe { MonitorFromRect(&owner_rect, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let work_area = if unsafe { GetMonitorInfoW(monitor, &mut mi).as_bool() } {
        mi.rcWork
    } else {
        RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        }
    };
    let max_h = (work_area.bottom - work_area.top - dpi.scale(48)).max(dpi.scale(260));
    let layout = PickerLayout::compute(dpi, max_h);

    let centered = center_and_clamp_dialog(owner, layout.width, layout.height);
    let dlg_w = centered.right - centered.left;
    let dlg_h = centered.bottom - centered.top;
    let dlg_x = centered.left;
    let raw_y = if owner_usable {
        let top_offset = dpi
            .scale(64)
            .min(((owner_rect.bottom - owner_rect.top) - dlg_h).max(0) / 4);
        owner_rect.top + top_offset.max(dpi.scale(24))
    } else {
        work_area.top + ((work_area.bottom - work_area.top) - dlg_h) / 5
    };
    let dlg_y = raw_y.clamp(work_area.top, (work_area.bottom - dlg_h).max(work_area.top));

    let cls = wide_z(PICKER_CLASS_NAME);
    let title_w = wide_z(&header_text(mode));
    let Ok(dlg) = (unsafe {
        CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            PCWSTR(cls.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            WS_POPUP | WS_CLIPCHILDREN,
            dlg_x,
            dlg_y,
            dlg_w,
            dlg_h,
            if owner_valid { Some(owner) } else { None },
            None,
            Some(hinst),
            None,
        )
    }) else {
        return None;
    };

    let p = &theme.palette;
    apply_immersive_dark_titlebar(dlg, p);
    let dwm_rounded = unsafe {
        let border = if p.kind == ThemeKind::HighContrast {
            p.text.0
        } else {
            p.divider.0
        };
        let _ = DwmSetWindowAttribute(
            dlg,
            DWMWA_BORDER_COLOR,
            &border as *const _ as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        let corner = DWMWCP_ROUND.0 as u32;
        DwmSetWindowAttribute(
            dlg,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const _,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
    };

    let gdi = DialogGdi::new(theme, dpi);

    let edit_cls = wide_z("EDIT");
    let edit_style = WS_CHILD
        | WS_VISIBLE
        | WS_TABSTOP
        | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(ES_AUTOHSCROLL as u32);
    let edit_hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(edit_cls.as_ptr()),
            PCWSTR::null(),
            edit_style,
            layout.edit_rect.left,
            layout.edit_rect.top,
            (layout.edit_rect.right - layout.edit_rect.left).max(40),
            (layout.edit_rect.bottom - layout.edit_rect.top).max(18),
            Some(dlg),
            Some(HMENU(IDC_PICKER_EDIT as *mut _)),
            Some(hinst),
            None,
        )
        .unwrap_or_default()
    };

    if !edit_hwnd.0.is_null() {
        apply_control_theme(edit_hwnd, p.kind == ThemeKind::Dark);
        let cue = wide_z(query_cue_text(mode));
        unsafe {
            let _ = SendMessageW(
                edit_hwnd,
                WM_SETFONT,
                Some(WPARAM(gdi.font_title.0 as usize)),
                Some(LPARAM(0)),
            );
            let _ = SendMessageW(
                edit_hwnd,
                EM_SETCUEBANNER_MSG,
                Some(WPARAM(1)),
                Some(LPARAM(cue.as_ptr() as isize)),
            );
        }
    }

    let initial_items = query_fn("");
    let initial_sel = reconcile_selection(None, &initial_items);

    let state = PickerDialogState {
        mode,
        theme,
        dpi,
        gdi: &gdi,
        layout,
        dwm_rounded,
        edit_hwnd,
        query_fn: &query_fn,
        items: RefCell::new(initial_items),
        selected_index: Cell::new(initial_sel),
        scroll_top: Cell::new(0),
        hover_index: Cell::new(None),
        hover_close: Cell::new(false),
        pressed_row: Cell::new(None),
        pressed_close: Cell::new(false),
        last_mouse_pt: Cell::new(None),
        done: Cell::new(false),
        selection: Cell::new(None),
    };

    let was_enabled = owner_valid && unsafe { IsWindowEnabled(owner).as_bool() };
    if owner_valid {
        unsafe {
            let _ = EnableWindow(owner, false);
        }
    }

    unsafe {
        SetWindowLongPtrW(
            dlg,
            GWLP_USERDATA,
            &state as *const PickerDialogState<'_> as isize,
        );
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
        if msg.message == WM_QUIT {
            unsafe {
                PostQuitMessage(msg.wParam.0 as i32);
            }
            break;
        }

        let is_dlg_msg = msg.hwnd == dlg || unsafe { IsChild(dlg, msg.hwnd).as_bool() };
        if msg.message == WM_KEYDOWN && is_dlg_msg {
            let vk = msg.wParam.0 as u16;
            if vk == VK_ESCAPE.0 {
                state.cancel();
                continue;
            } else if vk == VK_UP.0 {
                state.announce_change(dlg, || state.move_sel(-1));
                unsafe {
                    let _ = InvalidateRect(Some(dlg), None, false);
                }
                continue;
            } else if vk == VK_DOWN.0 {
                state.announce_change(dlg, || state.move_sel(1));
                unsafe {
                    let _ = InvalidateRect(Some(dlg), None, false);
                }
                continue;
            } else if vk == VK_PRIOR.0 {
                let page = state.layout.visible_rows as isize;
                state.announce_change(dlg, || state.move_sel(-page));
                unsafe {
                    let _ = InvalidateRect(Some(dlg), None, false);
                }
                continue;
            } else if vk == VK_NEXT.0 {
                let page = state.layout.visible_rows as isize;
                state.announce_change(dlg, || state.move_sel(page));
                unsafe {
                    let _ = InvalidateRect(Some(dlg), None, false);
                }
                continue;
            } else if vk == VK_RETURN.0 {
                state.confirm_current(is_ctrl_down());
                continue;
            } else if vk == b'A' as u16 && is_ctrl_down() && msg.hwnd == edit_hwnd {
                unsafe {
                    let _ =
                        SendMessageW(edit_hwnd, EM_SETSEL_MSG, Some(WPARAM(0)), Some(LPARAM(-1)));
                }
                continue;
            }
        }

        if msg.message == WM_CHAR && is_dlg_msg && msg.wParam.0 == 0x0A {
            // Suppress Ctrl+Enter newline character in single-line edit.
            continue;
        }

        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    let result = state.selection.get();
    if was_enabled {
        unsafe {
            let _ = EnableWindow(owner, true);
        }
    }
    unsafe {
        SetWindowLongPtrW(dlg, GWLP_USERDATA, 0);
        let _ = DestroyWindow(dlg);
        if owner_valid && IsWindow(Some(owner)).as_bool() {
            let _ = SetForegroundWindow(owner);
        }
    }
    drop(gdi);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_items() -> Vec<PickerDisplayItem> {
        vec![
            PickerDisplayItem {
                id: 10,
                title: "releases".into(),
                subtitle: "LightCommander".into(),
                badge: "Pinned".into(),
                path_display: r"C:\Users\dev\LightCommander\releases".into(),
            },
            PickerDisplayItem {
                id: 20,
                title: "Downloads".into(),
                subtitle: "C:\\Users\\dev".into(),
                badge: "Open tab".into(),
                path_display: r"C:\Users\dev\Downloads".into(),
            },
            PickerDisplayItem {
                id: 30,
                title: "Archive".into(),
                subtitle: "D:\\Backups".into(),
                badge: "Recent".into(),
                path_display: r"D:\Backups\Archive".into(),
            },
        ]
    }

    #[test]
    fn stable_selection_preserves_existing_id_and_falls_back_to_zero() {
        let items = sample_items();
        assert_eq!(reconcile_selection(Some(20), &items), Some(1));
        assert_eq!(reconcile_selection(Some(999), &items), Some(0));
        assert_eq!(reconcile_selection(None, &items), Some(0));
        assert_eq!(reconcile_selection(Some(20), &[]), None);
    }

    #[test]
    fn confirm_requires_non_empty_highlighted_item_and_ctrl_only_for_goto() {
        let items = sample_items();
        assert_eq!(
            confirm_selection(&[], Some(0), PickerDialogMode::GoTo, false),
            None
        );
        assert_eq!(
            confirm_selection(&items, None, PickerDialogMode::GoTo, true),
            None
        );
        assert_eq!(
            confirm_selection(&items, Some(1), PickerDialogMode::GoTo, true),
            Some(PickerSelection {
                item_id: 20,
                open_in_new_tab: true,
            })
        );
        assert_eq!(
            confirm_selection(&items, Some(1), PickerDialogMode::MoveTo { count: 3 }, true),
            Some(PickerSelection {
                item_id: 20,
                open_in_new_tab: false,
            })
        );
        assert_eq!(
            confirm_selection(
                &items,
                Some(2),
                PickerDialogMode::CopyTo { count: 1 },
                false
            ),
            Some(PickerSelection {
                item_id: 30,
                open_in_new_tab: false,
            })
        );
    }

    #[test]
    fn navigation_and_scroll_clamping_work() {
        assert_eq!(move_selection(None, 0, 1), None);
        assert_eq!(move_selection(Some(0), 5, -1), Some(0));
        assert_eq!(move_selection(Some(1), 5, 2), Some(3));
        assert_eq!(move_selection(Some(3), 5, 8), Some(4));

        assert_eq!(adjust_scroll_top(0, Some(9), 8, 12), 2);
        assert_eq!(adjust_scroll_top(4, Some(2), 8, 12), 2);
        assert_eq!(adjust_scroll_top(5, Some(5), 8, 6), 0);
    }

    #[test]
    fn header_texts_match_mode_and_count() {
        assert_eq!(header_text(PickerDialogMode::GoTo), "Go to folder");
        assert_eq!(
            header_text(PickerDialogMode::MoveTo { count: 1 }),
            "Move 1 item to..."
        );
        assert_eq!(
            header_text(PickerDialogMode::MoveTo { count: 3 }),
            "Move 3 items to..."
        );
        assert_eq!(
            header_text(PickerDialogMode::CopyTo { count: 4 }),
            "Copy 4 items to..."
        );
    }

    #[test]
    fn row_names_hold_everything_shown_in_the_row() {
        let mut item = sample_items().remove(0);
        assert_eq!(
            row_accessible_name(&item),
            r"releases, LightCommander, C:\Users\dev\LightCommander\releases, Pinned"
        );
        item.subtitle = item.path_display.clone();
        item.badge.clear();
        assert_eq!(
            row_accessible_name(&item),
            r"releases, C:\Users\dev\LightCommander\releases"
        );
    }

    #[test]
    fn bl088_the_command_palette_does_not_talk_about_folders() {
        let texts = |mode| {
            let (headline, hint) = no_match_text(mode);
            [query_cue_text(mode), headline, hint].map(str::to_lowercase)
        };
        for text in texts(PickerDialogMode::CommandPalette) {
            assert!(!text.contains("folder") && !text.contains("path"), "{text}");
        }
        for text in texts(PickerDialogMode::MoveTo { count: 1 }) {
            assert!(text.contains("folder"), "{text}");
        }
    }

    #[test]
    fn keyboard_moves_in_the_picker_are_spoken_and_mouse_moves_are_not() {
        use crate::ui::theme::Palette;
        use std::rc::Rc;
        use windows::Win32::UI::WindowsAndMessaging::SetWindowTextW;

        let theme = ThemeResources::new(Palette::light(), 96);
        let dpi = DpiMetrics::from_dpi(96, false, false);
        let gdi = DialogGdi::new(&theme, &dpi);
        let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).unwrap().into() };
        ensure_picker_class(hinst);
        // Never shown.
        let make_window = |class: &str| unsafe {
            let class = wide_z(class);
            CreateWindowExW(
                Default::default(),
                PCWSTR(class.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                560,
                400,
                None,
                None,
                Some(hinst),
                None,
            )
            .unwrap()
        };
        let (dlg, edit) = (make_window(PICKER_CLASS_NAME), make_window("EDIT"));
        let query = |text: &str| -> Vec<PickerDisplayItem> {
            let mut items = sample_items();
            items.retain(|it| it.title.to_lowercase().contains(text));
            items
        };
        let state = PickerDialogState {
            mode: PickerDialogMode::GoTo,
            theme: &theme,
            dpi: &dpi,
            gdi: &gdi,
            layout: PickerLayout::compute(&dpi, 700),
            dwm_rounded: true,
            edit_hwnd: edit,
            query_fn: &query,
            items: RefCell::new(query("")),
            selected_index: Cell::new(Some(0)),
            scroll_top: Cell::new(0),
            hover_index: Cell::new(None),
            hover_close: Cell::new(false),
            pressed_row: Cell::new(None),
            pressed_close: Cell::new(false),
            last_mouse_pt: Cell::new(None),
            done: Cell::new(false),
            selection: Cell::new(None),
        };
        unsafe { SetWindowLongPtrW(dlg, GWLP_USERDATA, &state as *const _ as isize) };
        let spoken = Rc::new(RefCell::new(Vec::new()));
        let log = Rc::clone(&spoken);
        let _listening = crate::ui::accessibility::testing::listen(move |window, text| {
            assert_eq!(window, dlg);
            // As if a screen reader repainted the window from here.
            unsafe { SendMessageW(window, WM_MOUSEMOVE, None, Some(LPARAM(0))) };
            log.borrow_mut().push(text);
        });
        let heard = || -> Vec<String> {
            let names = spoken.take();
            names
                .iter()
                .map(|n: &String| n.split(',').next().unwrap().to_string())
                .collect()
        };
        let type_text = |text: &str| unsafe {
            let text = wide_z(text);
            SetWindowTextW(edit, PCWSTR(text.as_ptr())).unwrap();
            let change = WPARAM(IDC_PICKER_EDIT | (EN_CHANGE as usize) << 16);
            SendMessageW(dlg, WM_COMMAND, Some(change), Some(LPARAM(edit.0 as isize)));
        };

        state.announce_change(dlg, || state.move_sel(1));
        assert_eq!(heard(), ["Downloads"]);
        state.announce_change(dlg, || state.move_sel(-8));
        assert_eq!(heard(), ["releases"]);
        state.announce_change(dlg, || state.move_sel(-1));
        assert!(heard().is_empty(), "already at the first row");

        let row = state.layout.list_rect;
        let at = (row.left + 20) as isize | ((row.top + state.layout.row_h + 5) as isize) << 16;
        unsafe { SendMessageW(dlg, WM_MOUSEMOVE, None, Some(LPARAM(at))) };
        assert_eq!(state.selected_index.get(), Some(1));
        assert!(heard().is_empty(), "the mouse does not speak");

        type_text("down");
        assert!(heard().is_empty(), "the selected row stayed");
        type_text("arch");
        assert_eq!(heard(), ["Archive"]);
        type_text("none of them");
        assert_eq!(heard(), ["No matches"]);

        unsafe {
            SetWindowLongPtrW(dlg, GWLP_USERDATA, 0);
            DestroyWindow(edit).unwrap();
            DestroyWindow(dlg).unwrap();
        }
    }
}
