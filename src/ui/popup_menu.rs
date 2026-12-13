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
    GetCapture, ReleaseCapture, SetCapture, VK_DOWN, VK_END, VK_ESCAPE, VK_F10, VK_HOME, VK_MENU,
    VK_RETURN, VK_SPACE, VK_UP,
};
use windows::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SMALLICON, SHGetFileInfoW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DROPSHADOW, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DI_NORMAL, DefWindowProcW, DestroyIcon,
    DestroyWindow, DispatchMessageW, DrawIconEx, GWLP_USERDATA, GetMessageW, GetWindowLongPtrW,
    HICON, IDC_ARROW, LoadCursorW, MSG, PostQuitMessage, RegisterClassExW, SW_SHOWNOACTIVATE,
    SetCursor, SetWindowLongPtrW, TranslateMessage, WM_ACTIVATEAPP, WM_CANCELMODE,
    WM_CAPTURECHANGED, WM_CHAR, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_QUIT, WM_RBUTTONDOWN,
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
}

#[derive(Clone, Debug)]
pub enum PopupMenuEntry {
    Separator,
    Item(PopupMenuItem),
}

impl PopupMenuEntry {
    pub fn separator() -> Self {
        Self::Separator
    }
}

impl From<PopupMenuItem> for PopupMenuEntry {
    fn from(item: PopupMenuItem) -> Self {
        Self::Item(item)
    }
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
    matches!(entry, PopupMenuEntry::Item(item) if item.enabled)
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
        matches!(
            &entries[idx],
            PopupMenuEntry::Item(item)
                if item.enabled
                    && item
                        .label
                        .chars()
                        .next()
                        .is_some_and(|c| c.to_ascii_lowercase() == target)
        )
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
    height: i32,
    pad_x: i32,
    label_offset: i32,
    shortcut_w: i32,
    shortcut_gap: i32,
    right_inner_pad: i32,
    rows: Vec<RowBand>,
}

struct PopupRuntimeState<'a> {
    entries: &'a [PopupMenuEntry],
    layout: PopupLayout,
    palette: Palette,
    res: MenuPaintResources,
    dpi: u32,
    dwm_rounded: bool,
    active_index: Option<usize>,
    last_mouse_pt: Option<POINT>,
    pressed_in_menu: bool,
    chosen: u32,
    done: bool,
}

static REGISTER_POPUP_CLASS: Once = Once::new();
const POPUP_CLASS_NAME: &str = "LightCommanderPopupMenu";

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
    });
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

fn compute_layout(entries: &[PopupMenuEntry], res: &MenuPaintResources, dpi: u32) -> PopupLayout {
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
    unsafe {
        let hdc = GetDC(None);
        for entry in entries {
            if let PopupMenuEntry::Item(item) = entry {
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
        }
        if !hdc.is_invalid() {
            let _ = ReleaseDC(None, hdc);
        }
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
            PopupMenuEntry::Item(_) => row_h,
        };
        rows.push(RowBand {
            top: y,
            bottom: y + h,
        });
        y += h;
    }

    PopupLayout {
        width,
        height: y + pad_y,
        pad_x,
        label_offset,
        shortcut_w: max_shortcut_w,
        shortcut_gap,
        right_inner_pad,
        rows,
    }
}

pub fn show_popup_menu(
    owner: HWND,
    anchor: POINT,
    entries: &[PopupMenuEntry],
    palette: Palette,
    dpi: u32,
) -> u32 {
    if first_enabled_index(entries).is_none() {
        return 0;
    }

    let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
    ensure_popup_class(hinst);

    let res = MenuPaintResources::new(palette, dpi);
    let layout = compute_layout(entries, &res, dpi);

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

    let dwm_rounded = unsafe {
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
    };

    let mut state = PopupRuntimeState {
        entries,
        layout,
        palette,
        res,
        dpi,
        dwm_rounded,
        active_index: None,
        last_mouse_pt: None,
        pressed_in_menu: false,
        chosen: 0,
        done: false,
    };

    unsafe {
        SetWindowLongPtrW(popup, GWLP_USERDATA, &mut state as *mut _ as isize);
        let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(popup, SW_SHOWNOACTIVATE);
        let _ = SetCapture(popup);
    }

    let mut msg = MSG::default();
    while !state.done && unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        match msg.message {
            WM_QUIT => {
                state.done = true;
                unsafe {
                    PostQuitMessage(msg.wParam.0 as i32);
                }
                break;
            }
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
                state.done = true;
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = msg.wParam.0 as u16;
                if vk == VK_ESCAPE.0 || vk == VK_MENU.0 || vk == VK_F10.0 {
                    state.chosen = 0;
                    state.done = true;
                } else if vk == VK_DOWN.0 {
                    state.active_index = next_enabled_index(state.entries, state.active_index);
                    unsafe {
                        let _ = InvalidateRect(Some(popup), None, false);
                    }
                } else if vk == VK_UP.0 {
                    state.active_index = prev_enabled_index(state.entries, state.active_index);
                    unsafe {
                        let _ = InvalidateRect(Some(popup), None, false);
                    }
                } else if vk == VK_HOME.0 {
                    state.active_index = first_enabled_index(state.entries);
                    unsafe {
                        let _ = InvalidateRect(Some(popup), None, false);
                    }
                } else if vk == VK_END.0 {
                    state.active_index = last_enabled_index(state.entries);
                    unsafe {
                        let _ = InvalidateRect(Some(popup), None, false);
                    }
                } else if vk == VK_RETURN.0 || vk == VK_SPACE.0 {
                    if let Some(idx) = state.active_index
                        && let Some(PopupMenuEntry::Item(item)) = state.entries.get(idx)
                        && item.enabled
                    {
                        state.chosen = item.id;
                    }
                    state.done = true;
                } else {
                    unsafe {
                        let _ = TranslateMessage(&msg);
                    }
                }
            }
            WM_CHAR => {
                if let Some(ch) = char::from_u32(msg.wParam.0 as u32)
                    && ch.is_ascii_alphanumeric()
                    && let Some(next) = next_mnemonic_index(state.entries, state.active_index, ch)
                {
                    state.active_index = Some(next);
                    unsafe {
                        let _ = InvalidateRect(Some(popup), None, false);
                    }
                }
            }
            _ => unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            },
        }
    }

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
            let next = hit_test_row(
                &state.layout.rows,
                state.entries,
                pt.x,
                pt.y,
                state.layout.width,
                state.layout.pad_x,
            );
            if next != state.active_index {
                state.active_index = next;
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
            let pt = decode_client_pt(lparam);
            if pt.x < 0 || pt.y < 0 || pt.x >= state.layout.width || pt.y >= state.layout.height {
                state.done = true;
                return LRESULT(0);
            }
            state.pressed_in_menu = true;
            let hit = hit_test_row(
                &state.layout.rows,
                state.entries,
                pt.x,
                pt.y,
                state.layout.width,
                state.layout.pad_x,
            );
            if hit != state.active_index {
                state.active_index = hit;
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_RBUTTONUP => {
            if state.pressed_in_menu {
                let pt = decode_client_pt(lparam);
                if let Some(idx) = hit_test_row(
                    &state.layout.rows,
                    state.entries,
                    pt.x,
                    pt.y,
                    state.layout.width,
                    state.layout.pad_x,
                ) && let Some(PopupMenuEntry::Item(item)) = state.entries.get(idx)
                    && item.enabled
                {
                    state.chosen = item.id;
                    state.done = true;
                }
                state.pressed_in_menu = false;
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
                paint_menu(mem_dc, state);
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

unsafe fn paint_menu(hdc: HDC, state: &PopupRuntimeState<'_>) {
    let p = &state.palette;
    let r = &state.res;
    let lay = &state.layout;
    let dpi = state.dpi;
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
        if !state.dwm_rounded {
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

        for (idx, (band, entry)) in lay.rows.iter().zip(state.entries.iter()).enumerate() {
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
                    let hovered = state.active_index == Some(idx) && item.enabled;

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
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
