use crate::ui::accessibility::{announce, spoken_text};
use crate::ui::dpi::scale_dip;
use crate::ui::theme::{Palette, ThemeKind, make_font, read_text_scale_factor};
use std::path::Path;
use std::sync::Once;
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, CreateSolidBrush,
    DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER,
    DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, FrameRect, GetDC, GetMonitorInfoW,
    GetTextExtentPoint32W, HBRUSH, HDC, HFONT, HGDIOBJ, HPEN, InvalidateRect,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, PAINTSTRUCT, PS_SOLID, ReleaseDC,
    RoundRect, SRCCOPY, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, VK_DOWN, VK_END, VK_ESCAPE, VK_F10, VK_HOME, VK_LEFT,
    VK_MENU, VK_RETURN, VK_RIGHT, VK_SPACE, VK_UP,
};
use windows::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SMALLICON, SHGetFileInfoW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DROPSHADOW, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DI_NORMAL, DefWindowProcW, DestroyIcon,
    DestroyWindow, DispatchMessageW, DrawIconEx, GWLP_USERDATA, GetMessageW, GetWindowLongPtrW,
    HICON, IDC_ARROW, LoadCursorW, MSG, PostQuitMessage, RegisterClassExW, SW_SHOWNOACTIVATE,
    SetCursor, SetWindowLongPtrW, TranslateMessage, WHEEL_DELTA, WM_ACTIVATEAPP, WM_CANCELMODE,
    WM_CAPTURECHANGED, WM_CHAR, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SETCURSOR, WM_SYSKEYDOWN, WNDCLASSEXW, WS_CLIPSIBLINGS, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::PCWSTR;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuTone {
    Normal,
    Accent,
    Warm,
    Danger,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuIcon {
    None,
    Glyph(u16),
    AppOrGlyph { hicon: Option<isize>, fallback: u16 },
}

#[derive(Clone, Debug)]
pub struct PopupMenuItem {
    pub id: u32,
    pub label: String,
    pub shortcut: String,
    pub icon: MenuIcon,
    pub tone: MenuTone,
    pub checked: bool,
    pub enabled: bool,
    pub is_default: bool,
}

impl PopupMenuItem {
    pub fn new(id: u32, text: impl AsRef<str>) -> Self {
        let raw = text.as_ref();
        let (label, shortcut) = match raw.split_once('\t') {
            Some((l, s)) => (l.to_string(), s.to_string()),
            None => (raw.to_string(), String::new()),
        };
        Self {
            id,
            label,
            shortcut,
            icon: MenuIcon::None,
            tone: MenuTone::Normal,
            checked: false,
            enabled: true,
            is_default: false,
        }
    }

    pub fn glyph(mut self, code: u16) -> Self {
        self.icon = MenuIcon::Glyph(code);
        self
    }

    pub fn app_icon(mut self, hicon: Option<isize>, fallback: u16) -> Self {
        self.icon = MenuIcon::AppOrGlyph { hicon, fallback };
        self
    }

    pub fn tone(mut self, tone: MenuTone) -> Self {
        self.tone = tone;
        self
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn default_action(mut self, is_default: bool) -> Self {
        self.is_default = is_default;
        self
    }

    #[allow(dead_code)]
    pub fn submenu(label: impl Into<String>, children: Vec<PopupMenuEntry>) -> PopupSubmenu {
        PopupSubmenu::new(label, children)
    }
}

#[derive(Clone, Debug)]
pub struct PopupSubmenu {
    pub label: String,
    pub icon: MenuIcon,
    pub tone: MenuTone,
    pub enabled: bool,
    pub children: Vec<PopupMenuEntry>,
}

impl PopupSubmenu {
    pub fn new(label: impl Into<String>, children: Vec<PopupMenuEntry>) -> Self {
        Self {
            label: label.into(),
            icon: MenuIcon::None,
            tone: MenuTone::Normal,
            enabled: true,
            children,
        }
    }

    pub fn glyph(mut self, code: u16) -> Self {
        self.icon = MenuIcon::Glyph(code);
        self
    }

    #[allow(dead_code)]
    pub fn app_icon(mut self, hicon: Option<isize>, fallback: u16) -> Self {
        self.icon = MenuIcon::AppOrGlyph { hicon, fallback };
        self
    }

    #[allow(dead_code)]
    pub fn tone(mut self, tone: MenuTone) -> Self {
        self.tone = tone;
        self
    }

    #[allow(dead_code)]
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

#[derive(Clone, Debug)]
pub enum PopupMenuEntry {
    Separator,
    Item(PopupMenuItem),
    Submenu(PopupSubmenu),
}

impl PopupMenuEntry {
    pub fn separator() -> Self {
        Self::Separator
    }

    /// What a screen reader says for this row: name, state and shortcut.
    fn accessible_name(&self) -> String {
        let disabled = if is_enabled_item(self) {
            ""
        } else {
            "disabled"
        };
        match self {
            Self::Separator => String::new(),
            Self::Item(item) => spoken_text(&[
                &item.label,
                if item.checked { "checked" } else { "" },
                disabled,
                &item.shortcut,
            ]),
            Self::Submenu(sub) => spoken_text(&[&sub.label, "submenu", disabled]),
        }
    }

    #[allow(dead_code)]
    pub fn submenu(label: impl Into<String>, children: Vec<PopupMenuEntry>) -> PopupSubmenu {
        PopupSubmenu::new(label, children)
    }
}

impl From<PopupMenuItem> for PopupMenuEntry {
    fn from(item: PopupMenuItem) -> Self {
        Self::Item(item)
    }
}

impl From<PopupSubmenu> for PopupMenuEntry {
    fn from(submenu: PopupSubmenu) -> Self {
        Self::Submenu(submenu)
    }
}

/// Remove leading, trailing, and consecutive separators, and recursively sanitize submenus.
/// Empty submenus are dropped so hiding inapplicable items never leaves orphan dividers.
pub fn sanitize_menu_entries(entries: &[PopupMenuEntry]) -> Vec<PopupMenuEntry> {
    let mut out: Vec<PopupMenuEntry> = Vec::with_capacity(entries.len());
    let mut pending_sep = false;

    for entry in entries {
        match entry {
            PopupMenuEntry::Separator => {
                if !out.is_empty() {
                    pending_sep = true;
                }
            }
            PopupMenuEntry::Item(item) => {
                if pending_sep {
                    out.push(PopupMenuEntry::Separator);
                    pending_sep = false;
                }
                out.push(PopupMenuEntry::Item(item.clone()));
            }
            PopupMenuEntry::Submenu(sub) => {
                // Only 1-level submenus are supported; flatten/ignore nested submenus safely.
                let flat_children: Vec<PopupMenuEntry> = sub
                    .children
                    .iter()
                    .filter(|c| !matches!(c, PopupMenuEntry::Submenu(_)))
                    .cloned()
                    .collect();
                let clean_children = sanitize_menu_entries(&flat_children);
                if clean_children.is_empty() {
                    continue;
                }
                if pending_sep {
                    out.push(PopupMenuEntry::Separator);
                    pending_sep = false;
                }
                let mut clean_sub = sub.clone();
                clean_sub.children = clean_children;
                out.push(PopupMenuEntry::Submenu(clean_sub));
            }
        }
    }

    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppIconSlot {
    LightFrame,
    LightPad,
    Everything,
}

impl AppIconSlot {
    fn index(self) -> usize {
        match self {
            Self::LightFrame => 0,
            Self::LightPad => 1,
            Self::Everything => 2,
        }
    }
}

#[derive(Default)]
pub struct AppIconCache {
    slots: [Option<Option<HICON>>; 3],
    dpi: u32,
}

impl AppIconCache {
    pub fn icon_for(
        &mut self,
        slot: AppIconSlot,
        exe_path: Option<&Path>,
        dpi: u32,
    ) -> Option<isize> {
        if self.dpi != dpi {
            self.clear();
            self.dpi = dpi;
        }
        let idx = slot.index();
        if let Some(cached) = self.slots[idx] {
            return cached.map(|h| h.0 as isize);
        }
        let hicon = exe_path.and_then(|p| extract_exe_icon(p, dpi));
        self.slots[idx] = Some(hicon);
        hicon.map(|h| h.0 as isize)
    }

    pub fn invalidate(&mut self, slot: AppIconSlot) {
        let idx = slot.index();
        if let Some(Some(hicon)) = self.slots[idx].take()
            && !hicon.is_invalid()
        {
            unsafe {
                let _ = DestroyIcon(hicon);
            }
        }
    }

    pub fn clear(&mut self) {
        for slot in &mut self.slots {
            if let Some(Some(hicon)) = slot.take()
                && !hicon.is_invalid()
            {
                unsafe {
                    let _ = DestroyIcon(hicon);
                }
            }
        }
    }
}

impl Drop for AppIconCache {
    fn drop(&mut self) {
        self.clear();
    }
}

fn extract_exe_icon(path: &Path, dpi: u32) -> Option<HICON> {
    let w: Vec<u16> = path
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let size_flag = if dpi >= 144 {
        SHGFI_LARGEICON
    } else {
        SHGFI_SMALLICON
    };
    let mut info = SHFILEINFOW::default();
    let res = unsafe {
        SHGetFileInfoW(
            PCWSTR(w.as_ptr()),
            Default::default(),
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | size_flag,
        )
    };
    if res != 0 && !info.hIcon.is_invalid() {
        Some(info.hIcon)
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug)]
struct RowBand {
    top: i32,
    bottom: i32,
}

fn is_enabled_item(entry: &PopupMenuEntry) -> bool {
    match entry {
        PopupMenuEntry::Item(item) => item.enabled,
        PopupMenuEntry::Submenu(sub) => sub.enabled && first_enabled_index(&sub.children).is_some(),
        PopupMenuEntry::Separator => false,
    }
}

fn place_menu_on_monitor(anchor: POINT, width: i32, height: i32, work_area: RECT) -> POINT {
    let x = if anchor.x + width <= work_area.right {
        anchor.x
    } else {
        anchor.x - width
    };
    let y = if anchor.y + height <= work_area.bottom {
        anchor.y
    } else {
        anchor.y - height
    };
    let max_x = (work_area.right - width).max(work_area.left);
    let max_y = (work_area.bottom - height).max(work_area.top);
    POINT {
        x: x.clamp(work_area.left, max_x),
        y: y.clamp(work_area.top, max_y),
    }
}

#[allow(clippy::too_many_arguments)]
fn place_submenu_on_monitor(
    parent_pos: POINT,
    parent_w: i32,
    row_top: i32,
    pad_y: i32,
    overlap: i32,
    sub_w: i32,
    sub_h: i32,
    work_area: RECT,
) -> POINT {
    let right_x = parent_pos.x + parent_w - overlap;
    let left_x = parent_pos.x - sub_w + overlap;
    let x = if right_x + sub_w <= work_area.right {
        right_x
    } else if left_x >= work_area.left {
        left_x
    } else {
        right_x
    };
    let desired_y = parent_pos.y + row_top - pad_y;
    let y = if desired_y + sub_h <= work_area.bottom {
        desired_y
    } else {
        work_area.bottom - sub_h
    };
    let max_x = (work_area.right - sub_w).max(work_area.left);
    let max_y = (work_area.bottom - sub_h).max(work_area.top);
    POINT {
        x: x.clamp(work_area.left, max_x),
        y: y.clamp(work_area.top, max_y),
    }
}

fn first_enabled_index(entries: &[PopupMenuEntry]) -> Option<usize> {
    entries.iter().position(is_enabled_item)
}

fn last_enabled_index(entries: &[PopupMenuEntry]) -> Option<usize> {
    entries.iter().rposition(is_enabled_item)
}

fn next_enabled_index(entries: &[PopupMenuEntry], current: Option<usize>) -> Option<usize> {
    if entries.is_empty() {
        return None;
    }
    let start = match current {
        Some(idx) if idx + 1 < entries.len() => idx + 1,
        _ => return first_enabled_index(entries),
    };
    (start..entries.len())
        .chain(0..start)
        .find(|&idx| is_enabled_item(&entries[idx]))
}

fn prev_enabled_index(entries: &[PopupMenuEntry], current: Option<usize>) -> Option<usize> {
    if entries.is_empty() {
        return None;
    }
    let start = match current {
        Some(idx) if idx > 0 => idx - 1,
        _ => return last_enabled_index(entries),
    };
    (0..=start)
        .rev()
        .chain((start + 1..entries.len()).rev())
        .find(|&idx| is_enabled_item(&entries[idx]))
}

fn next_mnemonic_index(
    entries: &[PopupMenuEntry],
    current: Option<usize>,
    ch: char,
) -> Option<usize> {
    if entries.is_empty() {
        return None;
    }
    let target = ch.to_ascii_lowercase();
    let start = current.map_or(0, |i| (i + 1) % entries.len());
    (start..entries.len()).chain(0..start).find(|&idx| {
        if !is_enabled_item(&entries[idx]) {
            return false;
        }
        let label = match &entries[idx] {
            PopupMenuEntry::Item(item) => item.label.as_str(),
            PopupMenuEntry::Submenu(sub) => sub.label.as_str(),
            PopupMenuEntry::Separator => return false,
        };
        label
            .chars()
            .next()
            .is_some_and(|c| c.to_ascii_lowercase() == target)
    })
}

fn hit_test_row(
    rows: &[RowBand],
    entries: &[PopupMenuEntry],
    x: i32,
    y: i32,
    width: i32,
    pad_x: i32,
) -> Option<usize> {
    if x < pad_x || x >= width - pad_x {
        return None;
    }
    for (idx, (band, entry)) in rows.iter().zip(entries.iter()).enumerate() {
        if y >= band.top && y < band.bottom {
            return is_enabled_item(entry).then_some(idx);
        }
    }
    None
}

struct MenuPaintResources {
    font_body: HFONT,
    font_semibold: HFONT,
    font_secondary: HFONT,
    font_icon: HFONT,
    brush_bg: HBRUSH,
    brush_sel: HBRUSH,
    brush_focus: HBRUSH,
    brush_divider: HBRUSH,
    brush_danger: HBRUSH,
    brush_danger_hover: HBRUSH,
    brush_sel_text: HBRUSH,
    pen_sel: HPEN,
    pen_danger_hover: HPEN,
}

impl MenuPaintResources {
    fn new(palette: Palette, dpi: u32) -> Self {
        let text_scale = read_text_scale_factor();
        let scaled_font = |dip: i32| -> i32 {
            let px = scale_dip(dip, dpi);
            -((px * text_scale as i32 + 50) / 100)
        };
        unsafe {
            Self {
                font_body: make_font("Segoe UI", scaled_font(14), 400),
                font_semibold: make_font("Segoe UI", scaled_font(14), 600),
                font_secondary: make_font("Segoe UI", scaled_font(13), 400),
                font_icon: make_font("Segoe Fluent Icons", -scale_dip(15, dpi), 400),
                brush_bg: CreateSolidBrush(palette.menu_bg),
                brush_sel: CreateSolidBrush(palette.selection),
                brush_focus: CreateSolidBrush(palette.focus),
                brush_divider: CreateSolidBrush(palette.divider),
                brush_danger: CreateSolidBrush(palette.danger),
                brush_danger_hover: CreateSolidBrush(palette.danger_hover),
                brush_sel_text: CreateSolidBrush(palette.selection_text),
                pen_sel: CreatePen(PS_SOLID, 1, palette.selection),
                pen_danger_hover: CreatePen(PS_SOLID, 1, palette.danger_hover),
            }
        }
    }
}

impl Drop for MenuPaintResources {
    fn drop(&mut self) {
        unsafe {
            for obj in [
                HGDIOBJ(self.font_body.0),
                HGDIOBJ(self.font_semibold.0),
                HGDIOBJ(self.font_secondary.0),
                HGDIOBJ(self.font_icon.0),
                HGDIOBJ(self.brush_bg.0),
                HGDIOBJ(self.brush_sel.0),
                HGDIOBJ(self.brush_focus.0),
                HGDIOBJ(self.brush_divider.0),
                HGDIOBJ(self.brush_danger.0),
                HGDIOBJ(self.brush_danger_hover.0),
                HGDIOBJ(self.brush_sel_text.0),
                HGDIOBJ(self.pen_sel.0),
                HGDIOBJ(self.pen_danger_hover.0),
            ] {
                if !obj.0.is_null() {
                    let _ = DeleteObject(obj);
                }
            }
        }
    }
}

struct PopupLayout {
    width: i32,
    /// Window height, at most the height of the work area.
    height: i32,
    /// Height of all rows with padding. Larger than `height` when the menu scrolls.
    content_h: i32,
    /// How far the rows are scrolled up, in pixels.
    scroll: i32,
    pad_x: i32,
    pad_y: i32,
    label_offset: i32,
    shortcut_w: i32,
    shortcut_gap: i32,
    right_inner_pad: i32,
    rows: Vec<RowBand>,
}

impl PopupLayout {
    fn can_scroll(&self) -> bool {
        self.content_h > self.height
    }

    fn contains(&self, pt: POINT) -> bool {
        pt.x >= 0 && pt.y >= 0 && pt.x < self.width && pt.y < self.height
    }

    /// Row at a point in window coordinates.
    fn hit_test(&self, entries: &[PopupMenuEntry], pt: POINT) -> Option<usize> {
        // Rows scrolled out of view continue above and below the window.
        if !self.contains(pt) {
            return None;
        }
        hit_test_row(
            &self.rows,
            entries,
            pt.x,
            pt.y + self.scroll,
            self.width,
            self.pad_x,
        )
    }

    fn scroll_to(&mut self, scroll: i32) -> bool {
        let next = scroll.clamp(0, (self.content_h - self.height).max(0));
        std::mem::replace(&mut self.scroll, next) != next
    }

    /// Scroll as little as needed to show the whole row.
    fn reveal_row(&mut self, row: Option<usize>) {
        if let Some(&band) = row.and_then(|idx| self.rows.get(idx)) {
            let highest = band.top - self.pad_y;
            let lowest = band.bottom + self.pad_y - self.height;
            self.scroll_to(self.scroll.min(highest).max(lowest));
        }
    }

    /// Top and bottom of the scroll thumb in window coordinates.
    fn scroll_thumb(&self, min_h: i32) -> Option<(i32, i32)> {
        if !self.can_scroll() {
            return None;
        }
        let track = self.height - 2 * self.pad_y;
        let thumb = (track * self.height / self.content_h).max(min_h).min(track);
        let top = self.pad_y + (track - thumb) * self.scroll / (self.content_h - self.height);
        Some((top, top + thumb))
    }
}

struct OpenSubmenu {
    parent_row: usize,
    hwnd: HWND,
    pos: POINT,
    layout: PopupLayout,
    dwm_rounded: bool,
    active_index: Option<usize>,
}

struct PopupRuntimeState<'a> {
    owner: HWND,
    hinst: HINSTANCE,
    parent_hwnd: HWND,
    pos: POINT,
    work_area: RECT,
    entries: &'a [PopupMenuEntry],
    layout: PopupLayout,
    palette: Palette,
    res: MenuPaintResources,
    dpi: u32,
    dwm_rounded: bool,
    active_index: Option<usize>,
    open_sub: Option<OpenSubmenu>,
    last_mouse_pt: Option<POINT>,
    pressed_in_menu: bool,
    /// Wheel movement too small to scroll by a pixel yet.
    wheel_rest: i32,
    chosen: u32,
    done: bool,
}

impl<'a> PopupRuntimeState<'a> {
    /// The highlighted row, and the one in its submenu if that is open.
    fn highlighted_row(&self) -> (Option<usize>, Option<usize>) {
        match self.open_sub {
            Some(ref sub) => (Some(sub.parent_row), sub.active_index),
            None => (self.active_index, None),
        }
    }

    fn highlighted_entry(&self) -> Option<&'a PopupMenuEntry> {
        let (row, child) = self.highlighted_row();
        let entry = self.entries.get(row?)?;
        match (entry, child) {
            (PopupMenuEntry::Submenu(sub), Some(child)) => sub.children.get(child),
            _ => Some(entry),
        }
    }

    fn close_open_submenu(&mut self) {
        if let Some(sub) = self.open_sub.take() {
            unsafe {
                SetWindowLongPtrW(sub.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(sub.hwnd);
            }
        }
    }

    /// Scroll the menu under the pointer. Returns false if there is nothing to scroll there.
    fn wheel(&mut self, screen_pt: POINT, delta: i32) -> bool {
        let relative_to = |pos: POINT| POINT {
            x: screen_pt.x - pos.x,
            y: screen_pt.y - pos.y,
        };
        let total = self.wheel_rest + delta * WHEEL_ROWS * scale_dip(32, self.dpi);
        let px = total / WHEEL_DELTA as i32;
        let rest = total % WHEEL_DELTA as i32;

        if let Some(ref mut sub) = self.open_sub {
            let pt = relative_to(sub.pos);
            if sub.layout.contains(pt) {
                if !sub.layout.can_scroll() {
                    return false;
                }
                self.wheel_rest = rest;
                if sub.layout.scroll_to(sub.layout.scroll - px)
                    && let Some(PopupMenuEntry::Submenu(sm)) = self.entries.get(sub.parent_row)
                {
                    sub.active_index = sub.layout.hit_test(&sm.children, pt);
                    unsafe {
                        let _ = InvalidateRect(Some(sub.hwnd), None, false);
                    }
                }
                return true;
            }
        }

        let pt = relative_to(self.pos);
        if !self.layout.contains(pt) || !self.layout.can_scroll() {
            return false;
        }
        self.wheel_rest = rest;
        if self.layout.scroll_to(self.layout.scroll - px) {
            // The row a submenu belongs to has moved away from it.
            self.close_open_submenu();
            self.active_index = self.layout.hit_test(self.entries, pt);
            unsafe {
                let _ = InvalidateRect(Some(self.parent_hwnd), None, false);
            }
        }
        true
    }

    fn open_submenu_for_row(&mut self, row_idx: usize, select_first: bool) {
        if let Some(ref mut sub) = self.open_sub
            && sub.parent_row == row_idx
        {
            if select_first
                && sub.active_index.is_none()
                && let Some(PopupMenuEntry::Submenu(sm)) = self.entries.get(row_idx)
            {
                sub.active_index = first_enabled_index(&sm.children);
                sub.layout.reveal_row(sub.active_index);
                unsafe {
                    let _ = InvalidateRect(Some(sub.hwnd), None, false);
                }
            }
            return;
        }
        self.close_open_submenu();
        let Some(PopupMenuEntry::Submenu(sm)) = self.entries.get(row_idx) else {
            return;
        };
        if !sm.enabled || first_enabled_index(&sm.children).is_none() {
            return;
        }
        let Some(band) = self.layout.rows.get(row_idx) else {
            return;
        };
        let mut sub_layout = compute_layout(
            &sm.children,
            &self.res,
            self.dpi,
            self.work_area.bottom - self.work_area.top,
        );
        let overlap = scale_dip(4, self.dpi);
        let sub_pos = place_submenu_on_monitor(
            self.pos,
            self.layout.width,
            band.top - self.layout.scroll,
            self.layout.pad_y,
            overlap,
            sub_layout.width,
            sub_layout.height,
            self.work_area,
        );
        let cls: Vec<u16> = SUBMENU_CLASS_NAME.encode_utf16().chain(Some(0)).collect();
        let Ok(sub_hwnd) = (unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                PCWSTR(cls.as_ptr()),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPSIBLINGS,
                sub_pos.x,
                sub_pos.y,
                sub_layout.width,
                sub_layout.height,
                Some(self.owner),
                None,
                Some(self.hinst),
                None,
            )
        }) else {
            return;
        };
        let dwm_rounded = apply_popup_dwm_attrs(sub_hwnd, self.palette);
        let initial_idx = if select_first {
            first_enabled_index(&sm.children)
        } else {
            None
        };
        sub_layout.reveal_row(initial_idx);
        self.open_sub = Some(OpenSubmenu {
            parent_row: row_idx,
            hwnd: sub_hwnd,
            pos: sub_pos,
            layout: sub_layout,
            dwm_rounded,
            active_index: initial_idx,
        });
        unsafe {
            SetWindowLongPtrW(sub_hwnd, GWLP_USERDATA, self as *mut _ as isize);
            let _ =
                windows::Win32::UI::WindowsAndMessaging::ShowWindow(sub_hwnd, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(Some(self.parent_hwnd), None, false);
        }
    }
}

/// Rows scrolled by one notch of the mouse wheel.
const WHEEL_ROWS: i32 = 3;

static REGISTER_POPUP_CLASS: Once = Once::new();
const POPUP_CLASS_NAME: &str = "LightCommanderPopupMenu";
const SUBMENU_CLASS_NAME: &str = "LightCommanderPopupSubmenu";

fn ensure_popup_class(hinst: HINSTANCE) {
    REGISTER_POPUP_CLASS.call_once(|| {
        let cls: Vec<u16> = POPUP_CLASS_NAME.encode_utf16().chain(Some(0)).collect();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DROPSHADOW | CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(popup_wnd_proc),
            hInstance: hinst,
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        unsafe {
            RegisterClassExW(&wc);
        }

        let sub_cls: Vec<u16> = SUBMENU_CLASS_NAME.encode_utf16().chain(Some(0)).collect();
        let sub_wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DROPSHADOW | CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(submenu_wnd_proc),
            hInstance: hinst,
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            lpszClassName: PCWSTR(sub_cls.as_ptr()),
            ..Default::default()
        };
        unsafe {
            RegisterClassExW(&sub_wc);
        }
    });
}

fn apply_popup_dwm_attrs(popup: HWND, palette: Palette) -> bool {
    unsafe {
        let dark: i32 = i32::from(palette.kind == ThemeKind::Dark);
        let _ = DwmSetWindowAttribute(
            popup,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        let border = if palette.kind == ThemeKind::HighContrast {
            palette.text.0
        } else {
            palette.divider.0
        };
        let _ = DwmSetWindowAttribute(
            popup,
            DWMWA_BORDER_COLOR,
            &border as *const _ as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        let corner = DWMWCP_ROUND.0 as u32;
        DwmSetWindowAttribute(
            popup,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const _,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
    }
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

fn compute_layout(
    entries: &[PopupMenuEntry],
    res: &MenuPaintResources,
    dpi: u32,
    max_height: i32,
) -> PopupLayout {
    let pad_x = scale_dip(5, dpi);
    let pad_y = scale_dip(6, dpi);
    let text_scale = read_text_scale_factor();
    let row_h = scale_dip((32 * text_scale as i32 + 50) / 100, dpi).max(scale_dip(32, dpi));
    let sep_h = scale_dip(9, dpi);
    let label_offset = scale_dip(36, dpi);
    let shortcut_gap = scale_dip(28, dpi);
    let right_inner_pad = scale_dip(12, dpi);

    let mut max_label_w = 0i32;
    let mut max_shortcut_w = 0i32;
    let mut has_submenu = false;
    unsafe {
        let hdc = GetDC(None);
        for entry in entries {
            match entry {
                PopupMenuEntry::Item(item) => {
                    let font = if item.is_default {
                        res.font_semibold
                    } else {
                        res.font_body
                    };
                    max_label_w = max_label_w.max(measure_text_width(hdc, font, &item.label));
                    if !item.shortcut.is_empty() {
                        max_shortcut_w = max_shortcut_w.max(measure_text_width(
                            hdc,
                            res.font_secondary,
                            &item.shortcut,
                        ));
                    }
                }
                PopupMenuEntry::Submenu(sub) => {
                    has_submenu = true;
                    max_label_w =
                        max_label_w.max(measure_text_width(hdc, res.font_body, &sub.label));
                }
                PopupMenuEntry::Separator => {}
            }
        }
        if !hdc.is_invalid() {
            let _ = ReleaseDC(None, hdc);
        }
    }
    if has_submenu {
        max_shortcut_w = max_shortcut_w.max(scale_dip(16, dpi));
    }

    let shortcut_section = if max_shortcut_w > 0 {
        shortcut_gap + max_shortcut_w
    } else {
        0
    };
    let width = (pad_x * 2 + label_offset + max_label_w + shortcut_section + right_inner_pad)
        .clamp(scale_dip(200, dpi), scale_dip(420, dpi));

    let mut rows = Vec::with_capacity(entries.len());
    let mut y = pad_y;
    for entry in entries {
        let h = match entry {
            PopupMenuEntry::Separator => sep_h,
            PopupMenuEntry::Item(_) | PopupMenuEntry::Submenu(_) => row_h,
        };
        rows.push(RowBand {
            top: y,
            bottom: y + h,
        });
        y += h;
    }

    PopupLayout {
        width,
        height: (y + pad_y).min(max_height),
        content_h: y + pad_y,
        scroll: 0,
        pad_x,
        pad_y,
        label_offset,
        shortcut_w: max_shortcut_w,
        shortcut_gap,
        right_inner_pad,
        rows,
    }
}

/// Fetch the next message for the menu loop, or false when the app is quitting. GetMessage
/// takes WM_QUIT off the queue, so it is posted again for the main loop.
fn next_menu_message(msg: &mut MSG) -> bool {
    let ret = unsafe { GetMessageW(msg, None, 0, 0).0 };
    if ret == 0 {
        unsafe {
            PostQuitMessage(msg.wParam.0 as i32);
        }
    }
    ret > 0
}

pub fn show_popup_menu(
    owner: HWND,
    anchor: POINT,
    entries: &[PopupMenuEntry],
    palette: Palette,
    dpi: u32,
) -> u32 {
    let clean_entries = sanitize_menu_entries(entries);
    if first_enabled_index(&clean_entries).is_none() {
        return 0;
    }

    let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
    ensure_popup_class(hinst);

    let res = MenuPaintResources::new(palette, dpi);
    let monitor = unsafe { MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST) };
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
    let layout = compute_layout(&clean_entries, &res, dpi, work_area.bottom - work_area.top);
    let pos = place_menu_on_monitor(anchor, layout.width, layout.height, work_area);

    let cls: Vec<u16> = POPUP_CLASS_NAME.encode_utf16().chain(Some(0)).collect();
    let Ok(popup) = (unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            PCWSTR(cls.as_ptr()),
            PCWSTR::null(),
            WS_POPUP | WS_CLIPSIBLINGS,
            pos.x,
            pos.y,
            layout.width,
            layout.height,
            Some(owner),
            None,
            Some(hinst),
            None,
        )
    }) else {
        return 0;
    };

    let dwm_rounded = apply_popup_dwm_attrs(popup, palette);

    let mut state = PopupRuntimeState {
        owner,
        hinst,
        parent_hwnd: popup,
        pos,
        work_area,
        entries: &clean_entries,
        layout,
        palette,
        res,
        dpi,
        dwm_rounded,
        active_index: None,
        open_sub: None,
        last_mouse_pt: None,
        pressed_in_menu: false,
        wheel_rest: 0,
        chosen: 0,
        done: false,
    };

    unsafe {
        SetWindowLongPtrW(popup, GWLP_USERDATA, &mut state as *mut _ as isize);
        let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(popup, SW_SHOWNOACTIVATE);
        let _ = SetCapture(popup);
    }

    let mut msg = MSG::default();
    while !state.done && next_menu_message(&mut msg) {
        let row_before = state.highlighted_row();
        match msg.message {
            WM_ACTIVATEAPP => {
                if msg.wParam.0 == 0 {
                    state.done = true;
                }
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            WM_CANCELMODE => {
                state.done = true;
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let delta = if msg.message == WM_MOUSEWHEEL {
                    ((msg.wParam.0 >> 16) & 0xFFFF) as i16 as i32
                } else {
                    0
                };
                // Wheel messages carry screen coordinates.
                if !state.wheel(decode_client_pt(msg.lParam), delta) {
                    state.done = true;
                }
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = msg.wParam.0 as u16;
                if vk == VK_MENU.0 || vk == VK_F10.0 {
                    state.chosen = 0;
                    state.done = true;
                } else if vk == VK_ESCAPE.0 {
                    if state.open_sub.is_some() {
                        state.close_open_submenu();
                        unsafe {
                            let _ = InvalidateRect(Some(popup), None, false);
                        }
                    } else {
                        state.chosen = 0;
                        state.done = true;
                    }
                } else if vk == VK_LEFT.0 {
                    if state.open_sub.is_some() {
                        state.close_open_submenu();
                        unsafe {
                            let _ = InvalidateRect(Some(popup), None, false);
                        }
                    }
                } else if vk == VK_RIGHT.0 {
                    if state.open_sub.is_none()
                        && let Some(idx) = state.active_index
                        && matches!(state.entries.get(idx), Some(PopupMenuEntry::Submenu(_)))
                    {
                        state.open_submenu_for_row(idx, true);
                    }
                } else if vk == VK_DOWN.0 || vk == VK_UP.0 || vk == VK_HOME.0 || vk == VK_END.0 {
                    if let Some(ref mut sub) = state.open_sub {
                        if let Some(PopupMenuEntry::Submenu(sm)) = state.entries.get(sub.parent_row)
                        {
                            sub.active_index = if vk == VK_DOWN.0 {
                                next_enabled_index(&sm.children, sub.active_index)
                            } else if vk == VK_UP.0 {
                                prev_enabled_index(&sm.children, sub.active_index)
                            } else if vk == VK_HOME.0 {
                                first_enabled_index(&sm.children)
                            } else {
                                last_enabled_index(&sm.children)
                            };
                            sub.layout.reveal_row(sub.active_index);
                            let sub_hwnd = sub.hwnd;
                            unsafe {
                                let _ = InvalidateRect(Some(sub_hwnd), None, false);
                            }
                        }
                    } else {
                        state.active_index = if vk == VK_DOWN.0 {
                            next_enabled_index(state.entries, state.active_index)
                        } else if vk == VK_UP.0 {
                            prev_enabled_index(state.entries, state.active_index)
                        } else if vk == VK_HOME.0 {
                            first_enabled_index(state.entries)
                        } else {
                            last_enabled_index(state.entries)
                        };
                        state.layout.reveal_row(state.active_index);
                        unsafe {
                            let _ = InvalidateRect(Some(popup), None, false);
                        }
                    }
                } else if vk == VK_RETURN.0 || vk == VK_SPACE.0 {
                    if let Some(ref sub) = state.open_sub {
                        if let Some(PopupMenuEntry::Submenu(sm)) = state.entries.get(sub.parent_row)
                            && let Some(cidx) = sub.active_index
                            && let Some(PopupMenuEntry::Item(item)) = sm.children.get(cidx)
                            && item.enabled
                        {
                            state.chosen = item.id;
                            state.done = true;
                        }
                    } else if let Some(idx) = state.active_index {
                        match state.entries.get(idx) {
                            Some(PopupMenuEntry::Item(item)) if item.enabled => {
                                state.chosen = item.id;
                                state.done = true;
                            }
                            Some(PopupMenuEntry::Submenu(_)) => {
                                state.open_submenu_for_row(idx, true);
                            }
                            _ => {
                                state.done = true;
                            }
                        }
                    } else {
                        state.done = true;
                    }
                } else {
                    unsafe {
                        let _ = TranslateMessage(&msg);
                    }
                }
            }
            WM_CHAR => {
                if let Some(ch) = char::from_u32(msg.wParam.0 as u32)
                    && ch.is_ascii_alphanumeric()
                {
                    if let Some(ref mut sub) = state.open_sub {
                        if let Some(PopupMenuEntry::Submenu(sm)) = state.entries.get(sub.parent_row)
                            && let Some(next) =
                                next_mnemonic_index(&sm.children, sub.active_index, ch)
                        {
                            sub.active_index = Some(next);
                            sub.layout.reveal_row(Some(next));
                            let sub_hwnd = sub.hwnd;
                            unsafe {
                                let _ = InvalidateRect(Some(sub_hwnd), None, false);
                            }
                        }
                    } else if let Some(next) =
                        next_mnemonic_index(state.entries, state.active_index, ch)
                    {
                        state.active_index = Some(next);
                        state.layout.reveal_row(Some(next));
                        unsafe {
                            let _ = InvalidateRect(Some(popup), None, false);
                        }
                    }
                }
            }
            _ => unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            },
        }

        // The menu never takes the focus, so its owner speaks for it.
        if matches!(msg.message, WM_KEYDOWN | WM_SYSKEYDOWN | WM_CHAR)
            && !state.done
            && state.highlighted_row() != row_before
            && let Some(entry) = state.highlighted_entry()
        {
            announce(owner, || entry.accessible_name());
        }
    }

    state.close_open_submenu();
    unsafe {
        if GetCapture() == popup {
            let _ = ReleaseCapture();
        }
        SetWindowLongPtrW(popup, GWLP_USERDATA, 0);
        let _ = DestroyWindow(popup);
    }

    state.chosen
}

fn decode_client_pt(lparam: LPARAM) -> POINT {
    POINT {
        x: (lparam.0 & 0xFFFF) as i16 as i32,
        y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    }
}

unsafe extern "system" fn popup_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut PopupRuntimeState<'_>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &mut *ptr };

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
        WM_MOUSEMOVE => {
            let pt = decode_client_pt(lparam);
            if state.last_mouse_pt == Some(pt) {
                return LRESULT(0);
            }
            state.last_mouse_pt = Some(pt);
            let screen_pt = POINT {
                x: state.pos.x + pt.x,
                y: state.pos.y + pt.y,
            };

            // Check open submenu first
            if let Some(ref mut sub) = state.open_sub {
                let sub_pt = POINT {
                    x: screen_pt.x - sub.pos.x,
                    y: screen_pt.y - sub.pos.y,
                };
                if sub_pt.x >= 0
                    && sub_pt.y >= 0
                    && sub_pt.x < sub.layout.width
                    && sub_pt.y < sub.layout.height
                {
                    if let Some(PopupMenuEntry::Submenu(sm)) = state.entries.get(sub.parent_row) {
                        let next_sub = sub.layout.hit_test(&sm.children, sub_pt);
                        if next_sub != sub.active_index {
                            sub.active_index = next_sub;
                            let sub_hwnd = sub.hwnd;
                            unsafe {
                                let _ = InvalidateRect(Some(sub_hwnd), None, false);
                            }
                        }
                    }
                    if state.active_index != Some(sub.parent_row) {
                        state.active_index = Some(sub.parent_row);
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    return LRESULT(0);
                }
            }

            let in_parent =
                pt.x >= 0 && pt.y >= 0 && pt.x < state.layout.width && pt.y < state.layout.height;
            if in_parent {
                let next = state.layout.hit_test(state.entries, pt);
                if let Some(idx) = next {
                    if matches!(state.entries.get(idx), Some(PopupMenuEntry::Submenu(_))) {
                        state.active_index = Some(idx);
                        state.open_submenu_for_row(idx, false);
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    } else {
                        state.close_open_submenu();
                        if state.active_index != Some(idx) {
                            state.active_index = Some(idx);
                            unsafe {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        }
                    }
                } else if let Some(ref mut sub) = state.open_sub {
                    if sub.active_index.is_some() {
                        sub.active_index = None;
                        let sub_hwnd = sub.hwnd;
                        unsafe {
                            let _ = InvalidateRect(Some(sub_hwnd), None, false);
                        }
                    }
                } else if state.active_index.is_some() {
                    state.active_index = None;
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            } else if let Some(ref mut sub) = state.open_sub {
                if sub.active_index.is_some() {
                    sub.active_index = None;
                    let sub_hwnd = sub.hwnd;
                    unsafe {
                        let _ = InvalidateRect(Some(sub_hwnd), None, false);
                    }
                }
            } else if state.active_index.is_some() {
                state.active_index = None;
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
            let pt = decode_client_pt(lparam);
            let screen_pt = POINT {
                x: state.pos.x + pt.x,
                y: state.pos.y + pt.y,
            };
            if let Some(ref mut sub) = state.open_sub {
                let sub_pt = POINT {
                    x: screen_pt.x - sub.pos.x,
                    y: screen_pt.y - sub.pos.y,
                };
                if sub_pt.x >= 0
                    && sub_pt.y >= 0
                    && sub_pt.x < sub.layout.width
                    && sub_pt.y < sub.layout.height
                {
                    state.pressed_in_menu = true;
                    if let Some(PopupMenuEntry::Submenu(sm)) = state.entries.get(sub.parent_row) {
                        let hit = sub.layout.hit_test(&sm.children, sub_pt);
                        if hit != sub.active_index {
                            sub.active_index = hit;
                            let sub_hwnd = sub.hwnd;
                            unsafe {
                                let _ = InvalidateRect(Some(sub_hwnd), None, false);
                            }
                        }
                    }
                    return LRESULT(0);
                }
            }
            if pt.x < 0 || pt.y < 0 || pt.x >= state.layout.width || pt.y >= state.layout.height {
                state.done = true;
                return LRESULT(0);
            }
            state.pressed_in_menu = true;
            let hit = state.layout.hit_test(state.entries, pt);
            if hit != state.active_index {
                state.active_index = hit;
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            if let Some(idx) = hit
                && matches!(state.entries.get(idx), Some(PopupMenuEntry::Submenu(_)))
            {
                state.open_submenu_for_row(idx, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_RBUTTONUP => {
            if state.pressed_in_menu {
                state.pressed_in_menu = false;
                let pt = decode_client_pt(lparam);
                let screen_pt = POINT {
                    x: state.pos.x + pt.x,
                    y: state.pos.y + pt.y,
                };
                if let Some(ref sub) = state.open_sub {
                    let sub_pt = POINT {
                        x: screen_pt.x - sub.pos.x,
                        y: screen_pt.y - sub.pos.y,
                    };
                    if sub_pt.x >= 0
                        && sub_pt.y >= 0
                        && sub_pt.x < sub.layout.width
                        && sub_pt.y < sub.layout.height
                        && let Some(PopupMenuEntry::Submenu(sm)) = state.entries.get(sub.parent_row)
                        && let Some(cidx) = sub.layout.hit_test(&sm.children, sub_pt)
                        && let Some(PopupMenuEntry::Item(item)) = sm.children.get(cidx)
                        && item.enabled
                    {
                        state.chosen = item.id;
                        state.done = true;
                        return LRESULT(0);
                    }
                }
                if let Some(idx) = state.layout.hit_test(state.entries, pt)
                    && let Some(PopupMenuEntry::Item(item)) = state.entries.get(idx)
                    && item.enabled
                {
                    state.chosen = item.id;
                    state.done = true;
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if HWND(lparam.0 as *mut _) != hwnd {
                state.done = true;
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe {
                let hdc = BeginPaint(hwnd, &mut ps);
                let mem_dc = CreateCompatibleDC(Some(hdc));
                let bmp = CreateCompatibleBitmap(hdc, state.layout.width, state.layout.height);
                let old_bmp = SelectObject(mem_dc, HGDIOBJ(bmp.0));
                paint_menu_surface(
                    mem_dc,
                    state.entries,
                    &state.layout,
                    &state.palette,
                    &state.res,
                    state.dpi,
                    state.dwm_rounded,
                    state.active_index,
                    state.open_sub.as_ref().map(|s| s.parent_row),
                );
                let _ = BitBlt(
                    hdc,
                    0,
                    0,
                    state.layout.width,
                    state.layout.height,
                    Some(mem_dc),
                    0,
                    0,
                    SRCCOPY,
                );
                let _ = SelectObject(mem_dc, old_bmp);
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(mem_dc);
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn submenu_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut PopupRuntimeState<'_>;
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
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe {
                let hdc = BeginPaint(hwnd, &mut ps);
                if let Some(ref sub) = state.open_sub
                    && sub.hwnd == hwnd
                    && let Some(PopupMenuEntry::Submenu(sm)) = state.entries.get(sub.parent_row)
                {
                    let mem_dc = CreateCompatibleDC(Some(hdc));
                    let bmp = CreateCompatibleBitmap(hdc, sub.layout.width, sub.layout.height);
                    let old_bmp = SelectObject(mem_dc, HGDIOBJ(bmp.0));
                    paint_menu_surface(
                        mem_dc,
                        &sm.children,
                        &sub.layout,
                        &state.palette,
                        &state.res,
                        state.dpi,
                        sub.dwm_rounded,
                        sub.active_index,
                        None,
                    );
                    let _ = BitBlt(
                        hdc,
                        0,
                        0,
                        sub.layout.width,
                        sub.layout.height,
                        Some(mem_dc),
                        0,
                        0,
                        SRCCOPY,
                    );
                    let _ = SelectObject(mem_dc, old_bmp);
                    let _ = DeleteObject(HGDIOBJ(bmp.0));
                    let _ = DeleteDC(mem_dc);
                }
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe fn draw_glyph_centered(hdc: HDC, font: HFONT, code: u16, rc: &RECT, color: COLORREF) {
    unsafe {
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        SetTextColor(hdc, color);
        let mut buf = [code];
        let mut r = *rc;
        DrawTextW(
            hdc,
            &mut buf,
            &mut r,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        let _ = SelectObject(hdc, old);
    }
}

fn glyph_color(tone: MenuTone, enabled: bool, hovered: bool, palette: &Palette) -> COLORREF {
    if !enabled {
        return palette.disabled;
    }
    if palette.kind == ThemeKind::HighContrast && hovered {
        return palette.selection_text;
    }
    match tone {
        MenuTone::Danger => palette.danger,
        MenuTone::Accent => palette.focus,
        MenuTone::Warm => palette.warm_accent,
        MenuTone::Normal => {
            if hovered {
                palette.focus
            } else {
                palette.secondary
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn paint_menu_surface(
    hdc: HDC,
    entries: &[PopupMenuEntry],
    lay: &PopupLayout,
    p: &Palette,
    r: &MenuPaintResources,
    dpi: u32,
    dwm_rounded: bool,
    active_index: Option<usize>,
    open_sub_row: Option<usize>,
) {
    let is_hc = p.kind == ThemeKind::HighContrast;

    unsafe {
        SetBkMode(hdc, TRANSPARENT);
        let full = RECT {
            left: 0,
            top: 0,
            right: lay.width,
            bottom: lay.height,
        };
        FillRect(hdc, &full, r.brush_bg);
        if !dwm_rounded {
            FrameRect(hdc, &full, r.brush_divider);
        }

        let rad = scale_dip(5, dpi);
        let accent_inset_x = scale_dip(3, dpi);
        let accent_w = scale_dip(3, dpi).max(2);
        let accent_inset_y = scale_dip(6, dpi);
        let ico_left_off = scale_dip(10, dpi);
        let ico_right_off = scale_dip(30, dpi);
        let ico_sz = scale_dip(16, dpi);
        let sep_inset = lay.pad_x + scale_dip(10, dpi);

        for (idx, (row, entry)) in lay.rows.iter().zip(entries.iter()).enumerate() {
            let band = RowBand {
                top: row.top - lay.scroll,
                bottom: row.bottom - lay.scroll,
            };
            if band.bottom <= 0 || band.top >= lay.height {
                continue;
            }
            match entry {
                PopupMenuEntry::Separator => {
                    let mid_y = (band.top + band.bottom) / 2;
                    let sep_rc = RECT {
                        left: sep_inset,
                        top: mid_y,
                        right: lay.width - sep_inset,
                        bottom: mid_y + 1,
                    };
                    FillRect(hdc, &sep_rc, r.brush_divider);
                }
                PopupMenuEntry::Item(item) => {
                    let pill = RECT {
                        left: lay.pad_x,
                        top: band.top,
                        right: lay.width - lay.pad_x,
                        bottom: band.bottom,
                    };
                    let hovered = active_index == Some(idx) && item.enabled;

                    if hovered {
                        let (fill_brush, border_pen, accent_brush) =
                            if item.tone == MenuTone::Danger && !is_hc {
                                (r.brush_danger_hover, r.pen_danger_hover, r.brush_danger)
                            } else if is_hc {
                                (r.brush_sel, r.pen_sel, r.brush_sel_text)
                            } else {
                                (r.brush_sel, r.pen_sel, r.brush_focus)
                            };
                        let old_b = SelectObject(hdc, HGDIOBJ(fill_brush.0));
                        let old_p = SelectObject(hdc, HGDIOBJ(border_pen.0));
                        let _ =
                            RoundRect(hdc, pill.left, pill.top, pill.right, pill.bottom, rad, rad);
                        let _ = SelectObject(hdc, old_b);
                        let _ = SelectObject(hdc, old_p);

                        let bar = RECT {
                            left: pill.left + accent_inset_x,
                            top: pill.top + accent_inset_y,
                            right: pill.left + accent_inset_x + accent_w,
                            bottom: pill.bottom - accent_inset_y,
                        };
                        FillRect(hdc, &bar, accent_brush);
                    }

                    let ico_rc = RECT {
                        left: pill.left + ico_left_off,
                        top: pill.top,
                        right: pill.left + ico_right_off,
                        bottom: pill.bottom,
                    };

                    if item.checked {
                        let chk_color = if !item.enabled {
                            p.disabled
                        } else if is_hc && hovered {
                            p.selection_text
                        } else {
                            p.focus
                        };
                        draw_glyph_centered(hdc, r.font_icon, 0xE73E, &ico_rc, chk_color);
                    } else {
                        match item.icon {
                            MenuIcon::AppOrGlyph {
                                hicon: Some(raw), ..
                            } => {
                                let ix = ico_rc.left + ((ico_rc.right - ico_rc.left) - ico_sz) / 2;
                                let iy = ico_rc.top + ((ico_rc.bottom - ico_rc.top) - ico_sz) / 2;
                                let _ = DrawIconEx(
                                    hdc,
                                    ix,
                                    iy,
                                    HICON(raw as *mut _),
                                    ico_sz,
                                    ico_sz,
                                    0,
                                    None,
                                    DI_NORMAL,
                                );
                            }
                            MenuIcon::Glyph(code)
                            | MenuIcon::AppOrGlyph {
                                hicon: None,
                                fallback: code,
                            } => {
                                let c = glyph_color(item.tone, item.enabled, hovered, p);
                                draw_glyph_centered(hdc, r.font_icon, code, &ico_rc, c);
                            }
                            MenuIcon::None => {}
                        }
                    }

                    let shortcut_reserve = if lay.shortcut_w > 0 {
                        lay.shortcut_w + lay.shortcut_gap
                    } else {
                        0
                    };
                    let mut label_rc = RECT {
                        left: pill.left + lay.label_offset,
                        top: pill.top,
                        right: (pill.right - lay.right_inner_pad - shortcut_reserve)
                            .max(pill.left + lay.label_offset + 8),
                        bottom: pill.bottom,
                    };
                    let label_font = if item.is_default {
                        r.font_semibold
                    } else {
                        r.font_body
                    };
                    let text_color = if !item.enabled {
                        p.disabled
                    } else if is_hc && hovered {
                        p.selection_text
                    } else if item.tone == MenuTone::Danger && hovered {
                        p.danger
                    } else {
                        p.text
                    };
                    let old_f = SelectObject(hdc, HGDIOBJ(label_font.0));
                    SetTextColor(hdc, text_color);
                    let mut label_w: Vec<u16> = item.label.encode_utf16().collect();
                    DrawTextW(
                        hdc,
                        &mut label_w,
                        &mut label_rc,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                    );
                    let _ = SelectObject(hdc, old_f);

                    if !item.shortcut.is_empty() && lay.shortcut_w > 0 {
                        let mut sc_rc = RECT {
                            left: pill.right - lay.right_inner_pad - lay.shortcut_w,
                            top: pill.top,
                            right: pill.right - lay.right_inner_pad,
                            bottom: pill.bottom,
                        };
                        let sc_color = if !item.enabled {
                            p.disabled
                        } else if is_hc && hovered {
                            p.selection_text
                        } else if item.tone == MenuTone::Danger && hovered {
                            p.danger
                        } else {
                            p.secondary
                        };
                        let old_sf = SelectObject(hdc, HGDIOBJ(r.font_secondary.0));
                        SetTextColor(hdc, sc_color);
                        let mut sc_w: Vec<u16> = item.shortcut.encode_utf16().collect();
                        DrawTextW(
                            hdc,
                            &mut sc_w,
                            &mut sc_rc,
                            DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                        );
                        let _ = SelectObject(hdc, old_sf);
                    }
                }
                PopupMenuEntry::Submenu(sub) => {
                    let pill = RECT {
                        left: lay.pad_x,
                        top: band.top,
                        right: lay.width - lay.pad_x,
                        bottom: band.bottom,
                    };
                    let enabled = sub.enabled && first_enabled_index(&sub.children).is_some();
                    let hovered =
                        enabled && (active_index == Some(idx) || open_sub_row == Some(idx));

                    if hovered {
                        let (fill_brush, border_pen, accent_brush) =
                            if sub.tone == MenuTone::Danger && !is_hc {
                                (r.brush_danger_hover, r.pen_danger_hover, r.brush_danger)
                            } else if is_hc {
                                (r.brush_sel, r.pen_sel, r.brush_sel_text)
                            } else {
                                (r.brush_sel, r.pen_sel, r.brush_focus)
                            };
                        let old_b = SelectObject(hdc, HGDIOBJ(fill_brush.0));
                        let old_p = SelectObject(hdc, HGDIOBJ(border_pen.0));
                        let _ =
                            RoundRect(hdc, pill.left, pill.top, pill.right, pill.bottom, rad, rad);
                        let _ = SelectObject(hdc, old_b);
                        let _ = SelectObject(hdc, old_p);

                        let bar = RECT {
                            left: pill.left + accent_inset_x,
                            top: pill.top + accent_inset_y,
                            right: pill.left + accent_inset_x + accent_w,
                            bottom: pill.bottom - accent_inset_y,
                        };
                        FillRect(hdc, &bar, accent_brush);
                    }

                    let ico_rc = RECT {
                        left: pill.left + ico_left_off,
                        top: pill.top,
                        right: pill.left + ico_right_off,
                        bottom: pill.bottom,
                    };
                    match sub.icon {
                        MenuIcon::AppOrGlyph {
                            hicon: Some(raw), ..
                        } => {
                            let ix = ico_rc.left + ((ico_rc.right - ico_rc.left) - ico_sz) / 2;
                            let iy = ico_rc.top + ((ico_rc.bottom - ico_rc.top) - ico_sz) / 2;
                            let _ = DrawIconEx(
                                hdc,
                                ix,
                                iy,
                                HICON(raw as *mut _),
                                ico_sz,
                                ico_sz,
                                0,
                                None,
                                DI_NORMAL,
                            );
                        }
                        MenuIcon::Glyph(code)
                        | MenuIcon::AppOrGlyph {
                            hicon: None,
                            fallback: code,
                        } => {
                            let c = glyph_color(sub.tone, enabled, hovered, p);
                            draw_glyph_centered(hdc, r.font_icon, code, &ico_rc, c);
                        }
                        MenuIcon::None => {}
                    }

                    let shortcut_reserve = if lay.shortcut_w > 0 {
                        lay.shortcut_w + lay.shortcut_gap
                    } else {
                        0
                    };
                    let mut label_rc = RECT {
                        left: pill.left + lay.label_offset,
                        top: pill.top,
                        right: (pill.right - lay.right_inner_pad - shortcut_reserve)
                            .max(pill.left + lay.label_offset + 8),
                        bottom: pill.bottom,
                    };
                    let text_color = if !enabled {
                        p.disabled
                    } else if is_hc && hovered {
                        p.selection_text
                    } else if sub.tone == MenuTone::Danger && hovered {
                        p.danger
                    } else {
                        p.text
                    };
                    let old_f = SelectObject(hdc, HGDIOBJ(r.font_body.0));
                    SetTextColor(hdc, text_color);
                    let mut label_w: Vec<u16> = sub.label.encode_utf16().collect();
                    DrawTextW(
                        hdc,
                        &mut label_w,
                        &mut label_rc,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                    );
                    let _ = SelectObject(hdc, old_f);

                    let chev_w = scale_dip(14, dpi);
                    let chev_rc = RECT {
                        left: pill.right - lay.right_inner_pad - chev_w,
                        top: pill.top,
                        right: pill.right - lay.right_inner_pad,
                        bottom: pill.bottom,
                    };
                    let chev_color = if !enabled {
                        p.disabled
                    } else if is_hc && hovered {
                        p.selection_text
                    } else {
                        p.secondary
                    };
                    draw_glyph_centered(hdc, r.font_icon, 0xE76C, &chev_rc, chev_color);
                }
            }
        }

        if let Some((top, bottom)) = lay.scroll_thumb(scale_dip(16, dpi)) {
            let thumb = RECT {
                left: lay.width - scale_dip(4, dpi),
                top,
                right: lay.width - scale_dip(1, dpi),
                bottom,
            };
            FillRect(hdc, &thumb, r.brush_focus);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{PM_REMOVE, PeekMessageW, WM_QUIT};

    fn sample_entries() -> Vec<PopupMenuEntry> {
        vec![
            PopupMenuItem::new(1, "Open\tEnter").into(),
            PopupMenuItem::new(2, "Cut\tCtrl+X").enabled(false).into(),
            PopupMenuEntry::separator(),
            PopupMenuItem::new(3, "Copy\tCtrl+C").into(),
            PopupMenuItem::new(4, "Create shortcut").into(),
            PopupMenuItem::new(5, "Delete\tDel").into(),
        ]
    }

    #[test]
    fn popup_menu_item_splits_tab_shortcut() {
        let with_sc = PopupMenuItem::new(1, "Open\tEnter");
        assert_eq!(with_sc.label, "Open");
        assert_eq!(with_sc.shortcut, "Enter");

        let plain = PopupMenuItem::new(2, "Pin to sidebar");
        assert_eq!(plain.label, "Pin to sidebar");
        assert!(plain.shortcut.is_empty());
    }

    #[test]
    fn place_menu_flips_and_clamps_to_work_area() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1000,
            bottom: 800,
        };
        assert_eq!(
            place_menu_on_monitor(POINT { x: 100, y: 120 }, 240, 300, work),
            POINT { x: 100, y: 120 }
        );
        // Right edge flip
        assert_eq!(
            place_menu_on_monitor(POINT { x: 900, y: 120 }, 240, 300, work),
            POINT { x: 660, y: 120 }
        );
        // Bottom edge flip
        assert_eq!(
            place_menu_on_monitor(POINT { x: 100, y: 700 }, 240, 300, work),
            POINT { x: 100, y: 400 }
        );
        // Clamp when monitor is smaller than menu
        let tiny = RECT {
            left: 50,
            top: 40,
            right: 200,
            bottom: 180,
        };
        assert_eq!(
            place_menu_on_monitor(POINT { x: 10, y: 10 }, 240, 300, tiny),
            POINT { x: 50, y: 40 }
        );
    }

    #[test]
    fn keyboard_navigation_skips_separators_and_disabled_items() {
        let entries = sample_entries();
        assert_eq!(first_enabled_index(&entries), Some(0));
        assert_eq!(last_enabled_index(&entries), Some(5));

        assert_eq!(next_enabled_index(&entries, None), Some(0));
        assert_eq!(next_enabled_index(&entries, Some(0)), Some(3));
        assert_eq!(next_enabled_index(&entries, Some(5)), Some(0));

        assert_eq!(prev_enabled_index(&entries, None), Some(5));
        assert_eq!(prev_enabled_index(&entries, Some(3)), Some(0));
        assert_eq!(prev_enabled_index(&entries, Some(0)), Some(5));

        // Mnemonic cycling ignores disabled "Cut" and cycles Copy -> Create shortcut -> Copy
        assert_eq!(next_mnemonic_index(&entries, None, 'c'), Some(3));
        assert_eq!(next_mnemonic_index(&entries, Some(3), 'c'), Some(4));
        assert_eq!(next_mnemonic_index(&entries, Some(4), 'c'), Some(3));
        assert_eq!(next_mnemonic_index(&entries, None, 'z'), None);
    }

    #[test]
    fn hit_test_respects_padding_separators_and_disabled_items() {
        let entries = sample_entries();
        let rows = vec![
            RowBand { top: 6, bottom: 38 },
            RowBand {
                top: 38,
                bottom: 70,
            },
            RowBand {
                top: 70,
                bottom: 79,
            },
            RowBand {
                top: 79,
                bottom: 111,
            },
            RowBand {
                top: 111,
                bottom: 143,
            },
            RowBand {
                top: 143,
                bottom: 175,
            },
        ];
        // Outer horizontal padding ignored
        assert_eq!(hit_test_row(&rows, &entries, 2, 20, 240, 5), None);
        assert_eq!(hit_test_row(&rows, &entries, 236, 20, 240, 5), None);
        // Outer vertical padding ignored
        assert_eq!(hit_test_row(&rows, &entries, 40, 3, 240, 5), None);
        // Enabled item hits
        assert_eq!(hit_test_row(&rows, &entries, 40, 20, 240, 5), Some(0));
        // Disabled item ignored
        assert_eq!(hit_test_row(&rows, &entries, 40, 50, 240, 5), None);
        // Separator ignored
        assert_eq!(hit_test_row(&rows, &entries, 40, 74, 240, 5), None);
        // Enabled item below separator hits
        assert_eq!(hit_test_row(&rows, &entries, 40, 90, 240, 5), Some(3));
    }

    /// 20 rows of 30 px in a window that shows 200 px.
    fn scrolling_layout() -> (PopupLayout, Vec<PopupMenuEntry>) {
        let rows = (0..20)
            .map(|i| RowBand {
                top: 6 + i * 30,
                bottom: 36 + i * 30,
            })
            .collect();
        let entries = (0..20)
            .map(|i| PopupMenuItem::new(i + 1, format!("Row {i}")).into())
            .collect();
        let layout = PopupLayout {
            width: 240,
            height: 200,
            content_h: 612,
            scroll: 0,
            pad_x: 5,
            pad_y: 6,
            label_offset: 36,
            shortcut_w: 0,
            shortcut_gap: 28,
            right_inner_pad: 12,
            rows,
        };
        (layout, entries)
    }

    #[test]
    fn keyboard_selection_stays_inside_a_scrolled_menu() {
        let (mut lay, entries) = scrolling_layout();
        let mut current = None;
        // Down through every row and around to the first one, then up through all of them.
        for step in 0..45 {
            current = if step < 21 {
                next_enabled_index(&entries, current)
            } else {
                prev_enabled_index(&entries, current)
            };
            lay.reveal_row(current);
            let band = lay.rows[current.unwrap()];
            assert!(band.top - lay.scroll >= lay.pad_y, "step {step}");
            assert!(
                band.bottom - lay.scroll <= lay.height - lay.pad_y,
                "step {step}"
            );
        }

        lay.reveal_row(Some(19));
        assert_eq!(lay.scroll, 412);
        // A row that is already visible does not move the menu.
        lay.reveal_row(Some(16));
        assert_eq!(lay.scroll, 412);
        lay.reveal_row(Some(0));
        assert_eq!(lay.scroll, 0);
        lay.reveal_row(None);
        assert_eq!(lay.scroll, 0);
    }

    #[test]
    fn hit_test_follows_the_scroll_offset() {
        let (mut lay, entries) = scrolling_layout();
        let at = |y| POINT { x: 40, y };
        assert_eq!(lay.hit_test(&entries, at(10)), Some(0));
        assert!(lay.scroll_to(60));
        assert_eq!(lay.hit_test(&entries, at(10)), Some(2));
        // Hidden rows cannot be hit from outside the window.
        assert_eq!(lay.hit_test(&entries, at(-10)), None);
        assert_eq!(lay.hit_test(&entries, at(200)), None);
    }

    #[test]
    fn scroll_offset_and_thumb_stay_in_range() {
        let (mut lay, _) = scrolling_layout();
        assert_eq!(lay.scroll_thumb(16), Some((6, 67)));
        assert!(!lay.scroll_to(-50));
        assert!(lay.scroll_to(9999));
        assert_eq!(lay.scroll, 412);
        assert_eq!(lay.scroll_thumb(16), Some((133, 194)));

        lay.height = lay.content_h;
        assert!(lay.scroll_to(50));
        assert_eq!(lay.scroll, 0);
        assert!(!lay.can_scroll());
        assert_eq!(lay.scroll_thumb(16), None);
    }

    #[test]
    fn menu_loop_passes_quit_on_with_its_exit_code() {
        // On its own thread, so the quit message cannot reach another test.
        std::thread::spawn(|| {
            let mut msg = MSG::default();
            unsafe {
                PostQuitMessage(7);
            }
            assert!(!next_menu_message(&mut msg));
            let mut again = MSG::default();
            assert!(unsafe { PeekMessageW(&mut again, None, 0, 0, PM_REMOVE).as_bool() });
            assert_eq!((again.message, again.wParam.0), (WM_QUIT, 7));
        })
        .join()
        .unwrap();
    }

    #[test]
    fn sanitize_strips_leading_trailing_consecutive_separators_and_empty_submenus() {
        let raw = vec![
            PopupMenuEntry::separator(),
            PopupMenuEntry::separator(),
            PopupMenuItem::new(1, "Open").into(),
            PopupMenuEntry::separator(),
            PopupMenuEntry::separator(),
            PopupSubmenu::new("Empty sub", vec![PopupMenuEntry::separator()]).into(),
            PopupMenuEntry::separator(),
            PopupSubmenu::new(
                "Sort by",
                vec![
                    PopupMenuEntry::separator(),
                    PopupMenuItem::new(10, "Name").into(),
                    PopupMenuEntry::separator(),
                    PopupMenuEntry::separator(),
                    PopupMenuItem::new(11, "Size").into(),
                    PopupMenuEntry::separator(),
                ],
            )
            .into(),
            PopupMenuEntry::separator(),
        ];
        let clean = sanitize_menu_entries(&raw);
        assert_eq!(clean.len(), 3);
        assert!(matches!(clean[0], PopupMenuEntry::Item(ref i) if i.id == 1));
        assert!(matches!(clean[1], PopupMenuEntry::Separator));
        match &clean[2] {
            PopupMenuEntry::Submenu(sub) => {
                assert_eq!(sub.label, "Sort by");
                assert_eq!(sub.children.len(), 3);
                assert!(matches!(sub.children[0], PopupMenuEntry::Item(ref i) if i.id == 10));
                assert!(matches!(sub.children[1], PopupMenuEntry::Separator));
                assert!(matches!(sub.children[2], PopupMenuEntry::Item(ref i) if i.id == 11));
            }
            _ => panic!("expected sanitized submenu"),
        }
    }

    #[test]
    fn place_submenu_opens_right_flips_left_and_clamps_vertically() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1000,
            bottom: 600,
        };
        // Room on right
        assert_eq!(
            place_submenu_on_monitor(POINT { x: 100, y: 100 }, 220, 40, 6, 4, 200, 180, work),
            POINT { x: 316, y: 134 }
        );
        // Flip to left near right monitor edge
        assert_eq!(
            place_submenu_on_monitor(POINT { x: 760, y: 100 }, 220, 40, 6, 4, 200, 180, work),
            POINT { x: 564, y: 134 }
        );
        // Clamp bottom edge
        assert_eq!(
            place_submenu_on_monitor(POINT { x: 100, y: 450 }, 220, 80, 6, 4, 200, 180, work),
            POINT { x: 316, y: 420 }
        );
    }

    #[test]
    fn submenu_is_navigable_and_matchable_by_mnemonic() {
        let entries = vec![
            PopupMenuItem::new(1, "Refresh").into(),
            PopupSubmenu::new("Sort by", vec![PopupMenuItem::new(2, "Name").into()]).into(),
            PopupSubmenu::new(
                "Disabled sub",
                vec![PopupMenuItem::new(3, "Noop").enabled(false).into()],
            )
            .into(),
        ];
        assert!(is_enabled_item(&entries[1]));
        assert!(!is_enabled_item(&entries[2]));
        assert_eq!(next_enabled_index(&entries, Some(0)), Some(1));
        assert_eq!(next_enabled_index(&entries, Some(1)), Some(0));
        assert_eq!(next_mnemonic_index(&entries, None, 's'), Some(1));
        assert_eq!(next_mnemonic_index(&entries, None, 'd'), None);
    }

    #[test]
    fn contrast_themes_keep_menu_rows_readable() {
        use crate::ui::theme::contrast_test::{Painted, THEMES};
        let entries: Vec<PopupMenuEntry> = vec![
            PopupMenuItem::new(1, "Details\tCtrl+1")
                .checked(true)
                .into(),
            PopupMenuItem::new(2, "Delete\tDel")
                .tone(MenuTone::Danger)
                .into(),
            PopupMenuItem::new(3, "Paste").enabled(false).into(),
            PopupSubmenu::new("Sort by", vec![PopupMenuItem::new(4, "Name").into()]).into(),
        ];
        for (name, colors) in THEMES {
            let p = Palette::from_contrast_colors(colors);
            let res = MenuPaintResources::new(p, 192);
            let lay = compute_layout(&entries, &res, 192, 2000);
            for active in [None, Some(0), Some(1), Some(2), Some(3)] {
                let image = Painted::new(lay.width, lay.height, |dc| unsafe {
                    paint_menu_surface(dc, &entries, &lay, &p, &res, 192, true, active, None);
                });
                for (row, band) in lay.rows.iter().enumerate() {
                    // Without the accent bar at the left.
                    let rc = RECT {
                        left: lay.pad_x + 20,
                        top: band.top + 8,
                        right: lay.width - lay.pad_x - 8,
                        bottom: band.bottom - 8,
                    };
                    let (ground, contrast) = image.legibility(&rc);
                    let lit = active == Some(row) && is_enabled_item(&entries[row]);
                    let expected = if lit { colors.highlight } else { colors.window };
                    assert_eq!(ground, expected, "{name}: row {row}, active {active:?}");
                    assert!(contrast >= 3.0, "{name}: row {row} has {contrast:.1}");
                }
            }
        }
    }

    #[test]
    fn row_names_tell_state_and_shortcut() {
        let name = |entry: PopupMenuEntry| entry.accessible_name();
        let item = |text| PopupMenuItem::new(1, text);
        assert_eq!(name(item("Cut\tCtrl+X").into()), "Cut, Ctrl+X");
        assert_eq!(
            name(item("Paste\tCtrl+V").enabled(false).into()),
            "Paste, disabled, Ctrl+V"
        );
        assert_eq!(name(item("Name").checked(true).into()), "Name, checked");
        let sub =
            |enabled| PopupSubmenu::new("Sort by", vec![item("Name").enabled(enabled).into()]);
        assert_eq!(name(sub(true).into()), "Sort by, submenu");
        assert_eq!(name(sub(false).into()), "Sort by, submenu, disabled");
    }

    unsafe extern "system" fn take_popup(hwnd: HWND, out: LPARAM) -> windows::core::BOOL {
        let mut name = [0u16; 64];
        let len =
            unsafe { windows::Win32::UI::WindowsAndMessaging::GetClassNameW(hwnd, &mut name) };
        if String::from_utf16_lossy(&name[..len as usize]) == POPUP_CLASS_NAME {
            unsafe { *(out.0 as *mut HWND) = hwnd };
        }
        true.into()
    }

    /// Runs the real menu loop on its own thread. All keys are in the queue before the menu
    /// opens, so mouse movement of the user cannot get in between.
    #[test]
    fn keyboard_moves_in_a_menu_are_spoken_and_mouse_moves_are_not() {
        use std::cell::RefCell;
        use std::rc::Rc;
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT;
        use windows::Win32::UI::WindowsAndMessaging::{
            EnumThreadWindows, PostThreadMessageW, SendMessageW,
        };
        let spoken = std::thread::spawn(|| {
            let thread = unsafe { GetCurrentThreadId() };
            let entries: Vec<PopupMenuEntry> = vec![
                PopupMenuItem::new(1, "Open\tEnter").into(),
                PopupMenuItem::new(2, "Cut").enabled(false).into(),
                PopupMenuItem::new(3, "Details\tCtrl+1")
                    .checked(true)
                    .into(),
                PopupSubmenu::new(
                    "Sort by",
                    vec![
                        PopupMenuItem::new(4, "Name").checked(true).into(),
                        PopupMenuItem::new(5, "Size").into(),
                    ],
                )
                .into(),
            ];
            let key = |msg: u32, code: u16| unsafe {
                PostThreadMessageW(thread, msg, WPARAM(code as usize), LPARAM(0)).unwrap();
            };
            for vk in [VK_DOWN, VK_SHIFT, VK_DOWN] {
                key(WM_KEYDOWN, vk.0);
            }
            key(WM_CHAR, u16::from(b's'));
            for vk in [
                VK_RIGHT, VK_DOWN, VK_HOME, VK_END, VK_LEFT, VK_HOME, VK_HOME, VK_ESCAPE, VK_ESCAPE,
            ] {
                key(WM_KEYDOWN, vk.0);
            }

            let log = Rc::new(RefCell::new(Vec::new()));
            let listener_log = Rc::clone(&log);
            let _listening = crate::ui::accessibility::testing::listen(move |_, text| {
                listener_log.borrow_mut().push(text);
                if listener_log.borrow().len() == 9 {
                    // The mouse passes over every row, up to the first, while the menu speaks.
                    let mut popup = HWND::default();
                    unsafe {
                        let out = LPARAM(&mut popup as *mut _ as isize);
                        let _ = EnumThreadWindows(thread, Some(take_popup), out);
                        assert!(!popup.is_invalid());
                        for y in (10..130).step_by(8).rev() {
                            let at = LPARAM(40 | y << 16);
                            SendMessageW(popup, WM_MOUSEMOVE, None, Some(at));
                        }
                    }
                }
            });
            let chosen = show_popup_menu(
                HWND::default(),
                POINT { x: 0, y: 0 },
                &entries,
                Palette::light(),
                96,
            );
            assert_eq!(chosen, 0);
            log.take()
        })
        .join()
        .unwrap();
        assert_eq!(
            spoken,
            [
                "Open, Enter",
                "Details, checked, Ctrl+1",
                "Sort by, submenu",
                "Name, checked",
                "Size",
                "Name, checked",
                "Size",
                "Sort by, submenu",
                "Open, Enter",
            ]
        );
    }
}
