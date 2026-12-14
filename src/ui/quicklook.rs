use crate::fs::thumbs::{
    create_wic_factory, decode_image_preview_with_factory, decode_shell_thumbnail,
    is_cloud_or_offline_attrs, is_raster_thumbnail_ext,
};
use crate::model::location::WidePath;
use crate::settings::clamp_rect_to_monitor;
use crate::shell::companions::{file_ext_lower, is_lightpad_text_ext};
use crate::shell::file_ops::strip_extended_prefix_string;
use crate::ui::listview::format_thousands;
use crate::ui::theme::{
    Palette, ThemeKind, apply_control_theme, apply_immersive_dark_titlebar, load_app_icon,
};
use std::cell::RefCell;
use std::io::Read;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::thread;
use windows::Win32::Foundation::{
    FILETIME, HINSTANCE, HWND, LPARAM, LRESULT, RECT, SYSTEMTIME, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLEARTYPE_QUALITY, CreateCompatibleDC, CreateDIBSection,
    CreateFontW, CreateSolidBrush, DIB_RGB_COLORS, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, FONT_CHARSET,
    FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FillRect, FrameRect, GetDC, HALFTONE, HBITMAP,
    HBRUSH, HDC, HFONT, HGDIOBJ, InvalidateRect, ReleaseDC, SRCCOPY, SelectObject, SetBkColor,
    SetBkMode, SetBrushOrgEx, SetStretchBltMode, SetTextColor, StretchBlt, TRANSPARENT,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FileTimeToLocalFileTime, FindClose, FindFirstFileW, FindNextFileW,
    GetFileAttributesExW, GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA, WIN32_FIND_DATAW,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Time::FileTimeToSystemTime;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SPACE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BN_CLICKED, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CreateWindowExW, DefWindowProcW, DestroyWindow,
    ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, GWLP_USERDATA, GetClientRect, GetWindowLongPtrW,
    GetWindowRect, HMENU, IDC_ARROW, LoadCursorW, PostMessageW, RegisterClassExW, SW_HIDE, SW_SHOW,
    SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowLongPtrW, SetWindowPos,
    SetWindowTextW, ShowWindow, WM_APP, WM_CLOSE, WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLOREDIT,
    WM_CTLCOLORSTATIC, WM_DPICHANGED, WM_ERASEBKGND, WM_NCDESTROY, WM_PAINT, WM_SETFONT, WM_SIZE,
    WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE,
    WS_VSCROLL,
};
use windows::core::PCWSTR;

const WM_APP_QUICKLOOK_READY: u32 = WM_APP + 70;
pub const WM_APP_QUICKLOOK_STEP: u32 = WM_APP + 71;
pub const WM_APP_QUICKLOOK_OPEN: u32 = WM_APP + 72;
pub const WM_APP_QUICKLOOK_CLOSE: u32 = WM_APP + 73;

const ID_QL_TEXT: usize = 2601;
const ID_QL_OPEN: u16 = 2602;
const ID_QL_CLOSE: u16 = 2603;

const MAX_TEXT_PREVIEW_BYTES: usize = 256 * 1024;
const QUICKLOOK_CLASS: &str = "LightCommanderQuickLookWnd";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickLookKind {
    Image,
    Text,
    Folder,
    Other,
}

const EXTRA_TEXT_EXTS: &[&str] = &[
    "txt",
    "md",
    "markdown",
    "json",
    "jsonc",
    "toml",
    "yaml",
    "yml",
    "xml",
    "csv",
    "tsv",
    "log",
    "ini",
    "cfg",
    "conf",
    "rs",
    "ts",
    "tsx",
    "js",
    "jsx",
    "mjs",
    "cjs",
    "py",
    "ps1",
    "psm1",
    "bat",
    "cmd",
    "sh",
    "bash",
    "zsh",
    "c",
    "h",
    "cpp",
    "hpp",
    "cc",
    "cs",
    "java",
    "go",
    "html",
    "htm",
    "css",
    "scss",
    "sql",
    "gitignore",
    "gitattributes",
    "env",
    "dockerfile",
    "makefile",
];

pub fn classify_quicklook_kind(path: &WidePath, is_dir: bool) -> QuickLookKind {
    if is_dir {
        return QuickLookKind::Folder;
    }
    let ext = file_ext_lower(path);
    let clean = ext.trim_start_matches('.');
    if is_raster_thumbnail_ext(clean) || clean == "ico" {
        return QuickLookKind::Image;
    }
    if is_lightpad_text_ext(&ext) || EXTRA_TEXT_EXTS.contains(&clean) {
        return QuickLookKind::Text;
    }
    let name = path.display_name().to_ascii_lowercase();
    if matches!(
        name.as_str(),
        "readme" | "license" | "changelog" | "makefile" | "dockerfile" | ".gitignore" | ".env"
    ) {
        return QuickLookKind::Text;
    }
    QuickLookKind::Other
}

pub fn decode_text_preview(bytes: &[u8]) -> Option<(String, usize, &'static str)> {
    if bytes.is_empty() {
        return Some((String::new(), 0, "UTF-8 (empty)"));
    }
    let (raw_text, encoding) = if bytes.starts_with(&[0xFF, 0xFE]) {
        let mut units = Vec::with_capacity((bytes.len() - 2) / 2);
        for chunk in bytes[2..].chunks_exact(2) {
            units.push(u16::from_le_bytes([chunk[0], chunk[1]]));
        }
        (String::from_utf16_lossy(&units), "UTF-16 LE")
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        let mut units = Vec::with_capacity((bytes.len() - 2) / 2);
        for chunk in bytes[2..].chunks_exact(2) {
            units.push(u16::from_be_bytes([chunk[0], chunk[1]]));
        }
        (String::from_utf16_lossy(&units), "UTF-16 BE")
    } else {
        let probe_len = bytes.len().min(8192);
        if bytes[..probe_len].contains(&0) {
            return None;
        }
        let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        (String::from_utf8_lossy(body).into_owned(), "UTF-8")
    };

    let mut normalized = String::with_capacity(raw_text.len() + 64);
    let mut lines = 1usize;
    let mut prev_cr = false;
    for ch in raw_text.chars() {
        match ch {
            '\r' => {
                normalized.push_str("\r\n");
                lines += 1;
                prev_cr = true;
            }
            '\n' => {
                if !prev_cr {
                    normalized.push_str("\r\n");
                    lines += 1;
                }
                prev_cr = false;
            }
            _ => {
                normalized.push(ch);
                prev_cr = false;
            }
        }
    }
    Some((normalized, lines, encoding))
}

pub fn fit_preview_rect(canvas: RECT, img_w: u32, img_h: u32, pad: i32) -> RECT {
    let avail_w = (canvas.right - canvas.left - pad * 2).max(16) as f64;
    let avail_h = (canvas.bottom - canvas.top - pad * 2).max(16) as f64;
    let w = img_w.max(1) as f64;
    let h = img_h.max(1) as f64;
    let scale = (avail_w / w).min(avail_h / h).min(1.0);
    let dw = ((w * scale).round() as i32).max(1);
    let dh = ((h * scale).round() as i32).max(1);
    let x = canvas.left + ((canvas.right - canvas.left - dw) / 2);
    let y = canvas.top + ((canvas.bottom - canvas.top - dh) / 2);
    RECT {
        left: x,
        top: y,
        right: x + dw,
        bottom: y + dh,
    }
}

#[derive(Clone)]
enum PreviewContent {
    Image {
        width: u32,
        height: u32,
        bgra: Vec<u8>,
    },
    Text {
        body: String,
    },
    Info {
        headline: String,
        subline: String,
    },
}

#[derive(Clone)]
struct QuickLookPayload {
    generation: u64,
    footer: String,
    content: PreviewContent,
}

struct QuickLookInner {
    hwnd: HWND,
    owner: HWND,
    palette: Palette,
    dpi: u32,
    font_ui: HFONT,
    font_title: HFONT,
    font_mono: HFONT,
    brush_page: HBRUSH,
    brush_bar: HBRUSH,
    brush_input: HBRUSH,
    brush_divider: HBRUSH,
    hwnd_text: HWND,
    btn_open: HWND,
    btn_close: HWND,
    gen_counter: Arc<AtomicU64>,
    pending_payload: Arc<Mutex<Option<QuickLookPayload>>>,
    current_hbmp: Option<(HBITMAP, u32, u32)>,
    current_text_active: bool,
    headline: String,
    subline: String,
    footer_text: String,
    loading: bool,
}

impl Drop for QuickLookInner {
    fn drop(&mut self) {
        self.clear_bitmap();
        unsafe {
            for f in [self.font_ui, self.font_title, self.font_mono] {
                if !f.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(f.0));
                }
            }
            for b in [
                self.brush_page,
                self.brush_bar,
                self.brush_input,
                self.brush_divider,
            ] {
                if !b.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(b.0));
                }
            }
        }
    }
}

impl QuickLookInner {
    fn clear_bitmap(&mut self) {
        if let Some((hb, _, _)) = self.current_hbmp.take()
            && !hb.is_invalid()
        {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(hb.0));
            }
        }
    }

    fn scale(&self, dip: i32) -> i32 {
        (dip * self.dpi as i32) / 96
    }

    fn footer_height(&self) -> i32 {
        self.scale(48)
    }

    fn layout_controls(&self) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        let w = (rc.right - rc.left).max(200);
        let h = (rc.bottom - rc.top).max(160);
        let fh = self.footer_height();
        let pad = self.scale(14);
        let btn_w = self.scale(132);
        let close_w = self.scale(84);
        let btn_h = self.scale(28);
        let btn_y = h - fh + (fh - btn_h) / 2;
        let close_x = w - pad - close_w;
        let open_x = close_x - self.scale(8) - btn_w;

        unsafe {
            let _ = SetWindowPos(
                self.btn_open,
                None,
                open_x,
                btn_y,
                btn_w,
                btn_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = SetWindowPos(
                self.btn_close,
                None,
                close_x,
                btn_y,
                close_w,
                btn_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = SetWindowPos(
                self.hwnd_text,
                None,
                pad,
                pad,
                (w - pad * 2).max(40),
                (h - fh - pad * 2).max(40),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn rebuild_fonts(&mut self) {
        unsafe {
            for f in [self.font_ui, self.font_title, self.font_mono] {
                if !f.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(f.0));
                }
            }
        }
        self.font_ui = create_font(-self.scale(13), 400, "Segoe UI");
        self.font_title = create_font(-self.scale(16), 600, "Segoe UI");
        self.font_mono = create_font(-self.scale(13), 400, "Consolas");
        unsafe {
            let _ = SendMessageW(
                self.hwnd_text,
                WM_SETFONT,
                Some(WPARAM(self.font_mono.0 as usize)),
                Some(LPARAM(1)),
            );
            let _ = SendMessageW(
                self.btn_open,
                WM_SETFONT,
                Some(WPARAM(self.font_ui.0 as usize)),
                Some(LPARAM(1)),
            );
            let _ = SendMessageW(
                self.btn_close,
                WM_SETFONT,
                Some(WPARAM(self.font_ui.0 as usize)),
                Some(LPARAM(1)),
            );
        }
    }

    fn apply_payload(&mut self, payload: QuickLookPayload) {
        if payload.generation != self.gen_counter.load(Ordering::Acquire) {
            return;
        }
        self.loading = false;
        self.footer_text = payload.footer;
        self.clear_bitmap();

        match payload.content {
            PreviewContent::Image {
                width,
                height,
                bgra,
            } => {
                self.current_text_active = false;
                unsafe {
                    let _ = ShowWindow(self.hwnd_text, SW_HIDE);
                }
                if let Some(hb) = create_bgra_bitmap(width, height, &bgra) {
                    self.current_hbmp = Some((hb, width, height));
                    self.headline.clear();
                    self.subline.clear();
                } else {
                    self.headline = "Unable to render image".to_string();
                    self.subline.clear();
                }
            }
            PreviewContent::Text { body } => {
                self.current_text_active = true;
                let w: Vec<u16> = body.encode_utf16().chain(Some(0)).collect();
                unsafe {
                    let _ = SetWindowTextW(self.hwnd_text, PCWSTR(w.as_ptr()));
                    let _ = ShowWindow(self.hwnd_text, SW_SHOW);
                }
                self.headline.clear();
                self.subline.clear();
            }
            PreviewContent::Info { headline, subline } => {
                self.current_text_active = false;
                unsafe {
                    let _ = ShowWindow(self.hwnd_text, SW_HIDE);
                }
                self.headline = headline;
                self.subline = subline;
            }
        }
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }
}

pub struct QuickLookWindow {
    hwnd: HWND,
    inner: Rc<RefCell<QuickLookInner>>,
}

impl QuickLookWindow {
    pub fn create(owner: HWND, palette: Palette) -> Result<Self, String> {
        register_quicklook_class();
        let dpi = unsafe { GetDpiForWindow(owner) }.max(96);
        let scale = |dip: i32| -> i32 { (dip * dpi as i32) / 96 };
        let win_w = scale(860);
        let win_h = scale(640);

        let mut orc = RECT::default();
        unsafe {
            let _ = GetWindowRect(owner, &mut orc);
        }
        let raw_x = orc.left + ((orc.right - orc.left) - win_w) / 2;
        let raw_y = orc.top + ((orc.bottom - orc.top) - win_h) / 2;
        let (x, y, cw, ch) = clamp_rect_to_monitor(raw_x, raw_y, win_w, win_h);

        let hinst: HINSTANCE =
            unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
        let cls = wide_z(QUICKLOOK_CLASS);
        let title = wide_z("Quick Look");
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(cls.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                x,
                y,
                cw,
                ch,
                Some(owner),
                None,
                Some(hinst),
                None,
            )
            .map_err(|e| format!("Failed to create Quick Look window: {e}"))?
        };

        apply_immersive_dark_titlebar(hwnd, &palette);
        let small_icon = load_app_icon(true);
        let big_icon = load_app_icon(false);
        unsafe {
            const WM_SETICON_MSG: u32 = 0x0080;
            if !small_icon.0.is_null() {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON_MSG,
                    Some(WPARAM(0)),
                    Some(LPARAM(small_icon.0 as isize)),
                );
            }
            if !big_icon.0.is_null() {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON_MSG,
                    Some(WPARAM(1)),
                    Some(LPARAM(big_icon.0 as isize)),
                );
            }
        }

        let edit_cls = wide_z("EDIT");
        let hwnd_text = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(edit_cls.as_ptr()),
                PCWSTR::null(),
                WS_CHILD
                    | WS_VSCROLL
                    | WS_TABSTOP
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                        ES_MULTILINE as u32 | ES_READONLY as u32 | ES_AUTOVSCROLL as u32,
                    ),
                0,
                0,
                100,
                100,
                Some(hwnd),
                Some(HMENU(ID_QL_TEXT as *mut _)),
                Some(hinst),
                None,
            )
            .map_err(|e| format!("Failed to create Quick Look text view: {e}"))?
        };
        apply_control_theme(hwnd_text, palette.kind == ThemeKind::Dark);

        let btn_cls = wide_z("BUTTON");
        let open_txt = wide_z("Open");
        let btn_open = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(btn_cls.as_ptr()),
                PCWSTR(open_txt.as_ptr()),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_TABSTOP
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                        BS_DEFPUSHBUTTON as u32,
                    ),
                0,
                0,
                120,
                28,
                Some(hwnd),
                Some(HMENU(ID_QL_OPEN as usize as *mut _)),
                Some(hinst),
                None,
            )
            .map_err(|e| format!("Failed to create Quick Look Open button: {e}"))?
        };
        let close_txt = wide_z("Close");
        let btn_close = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(btn_cls.as_ptr()),
                PCWSTR(close_txt.as_ptr()),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_TABSTOP
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_PUSHBUTTON as u32),
                0,
                0,
                84,
                28,
                Some(hwnd),
                Some(HMENU(ID_QL_CLOSE as usize as *mut _)),
                Some(hinst),
                None,
            )
            .map_err(|e| format!("Failed to create Quick Look Close button: {e}"))?
        };
        apply_control_theme(btn_open, palette.kind == ThemeKind::Dark);
        apply_control_theme(btn_close, palette.kind == ThemeKind::Dark);

        let inner = unsafe {
            Rc::new(RefCell::new(QuickLookInner {
                hwnd,
                owner,
                palette,
                dpi,
                font_ui: HFONT::default(),
                font_title: HFONT::default(),
                font_mono: HFONT::default(),
                brush_page: CreateSolidBrush(palette.page),
                brush_bar: CreateSolidBrush(palette.bar),
                brush_input: CreateSolidBrush(palette.input_bg),
                brush_divider: CreateSolidBrush(palette.divider),
                hwnd_text,
                btn_open,
                btn_close,
                gen_counter: Arc::new(AtomicU64::new(0)),
                pending_payload: Arc::new(Mutex::new(None)),
                current_hbmp: None,
                current_text_active: false,
                headline: String::new(),
                subline: String::new(),
                footer_text: String::new(),
                loading: true,
            }))
        };
        {
            let mut st = inner.borrow_mut();
            st.rebuild_fonts();
            st.layout_controls();
        }

        let ptr = Rc::into_raw(Rc::clone(&inner));
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            let _ = SetFocus(Some(hwnd));
        }

        Ok(Self { hwnd, inner })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn update_theme(&self, palette: Palette) {
        let mut st = self.inner.borrow_mut();
        st.palette = palette;
        unsafe {
            for b in [
                st.brush_page,
                st.brush_bar,
                st.brush_input,
                st.brush_divider,
            ] {
                if !b.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(b.0));
                }
            }
            st.brush_page = CreateSolidBrush(palette.page);
            st.brush_bar = CreateSolidBrush(palette.bar);
            st.brush_input = CreateSolidBrush(palette.input_bg);
            st.brush_divider = CreateSolidBrush(palette.divider);
        }
        apply_immersive_dark_titlebar(self.hwnd, &palette);
        apply_control_theme(st.hwnd_text, palette.kind == ThemeKind::Dark);
        apply_control_theme(st.btn_open, palette.kind == ThemeKind::Dark);
        apply_control_theme(st.btn_close, palette.kind == ThemeKind::Dark);
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    pub fn show_item(&self, path: &WidePath, is_dir: bool, open_label: &str) {
        let title_w = wide_z(&format!("{} — Quick Look", path.display_name()));
        let open_w = wide_z(open_label);
        let (generation, gen_arc, pending_arc, hwnd_raw) = {
            let mut st = self.inner.borrow_mut();
            let next_gen = st.gen_counter.fetch_add(1, Ordering::AcqRel) + 1;
            st.loading = true;
            st.clear_bitmap();
            st.current_text_active = false;
            st.headline.clear();
            st.subline.clear();
            st.footer_text = strip_extended_prefix_string(path);
            unsafe {
                let _ = ShowWindow(st.hwnd_text, SW_HIDE);
                let _ = SetWindowTextW(self.hwnd, PCWSTR(title_w.as_ptr()));
                let _ = SetWindowTextW(st.btn_open, PCWSTR(open_w.as_ptr()));
                let _ = InvalidateRect(Some(self.hwnd), None, true);
            }
            (
                next_gen,
                Arc::clone(&st.gen_counter),
                Arc::clone(&st.pending_payload),
                self.hwnd.0 as isize,
            )
        };

        let path_clone = path.clone();
        let _ = thread::Builder::new()
            .name("lc-quicklook".into())
            .spawn(move || {
                let _com =
                    ComAptGuard(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok());
                if gen_arc.load(Ordering::Acquire) != generation {
                    return;
                }
                let payload = build_quicklook_payload(generation, &path_clone, is_dir);
                if gen_arc.load(Ordering::Acquire) != generation {
                    return;
                }
                if let Ok(mut slot) = pending_arc.lock() {
                    *slot = Some(payload);
                }
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut _)),
                        WM_APP_QUICKLOOK_READY,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            });
    }

    pub fn handle_keydown(&self, msg_hwnd: HWND, vk: u16) -> bool {
        let (owner, hwnd_text, text_active) = {
            let st = self.inner.borrow();
            (st.owner, st.hwnd_text, st.current_text_active)
        };
        if vk == VK_SPACE.0 || vk == VK_ESCAPE.0 {
            unsafe {
                let _ = PostMessageW(Some(owner), WM_APP_QUICKLOOK_CLOSE, WPARAM(0), LPARAM(0));
            }
            return true;
        }
        if vk == VK_RETURN.0 {
            unsafe {
                let _ = PostMessageW(Some(owner), WM_APP_QUICKLOOK_OPEN, WPARAM(0), LPARAM(0));
            }
            return true;
        }
        if vk == VK_LEFT.0 || (vk == VK_UP.0 && !(text_active && msg_hwnd == hwnd_text)) {
            unsafe {
                let _ = PostMessageW(Some(owner), WM_APP_QUICKLOOK_STEP, WPARAM(0), LPARAM(0));
            }
            return true;
        }
        if vk == VK_RIGHT.0 || (vk == VK_DOWN.0 && !(text_active && msg_hwnd == hwnd_text)) {
            unsafe {
                let _ = PostMessageW(Some(owner), WM_APP_QUICKLOOK_STEP, WPARAM(1), LPARAM(0));
            }
            return true;
        }
        false
    }

    pub fn close(&self) {
        self.inner
            .borrow()
            .gen_counter
            .fetch_add(1, Ordering::AcqRel);
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn build_quicklook_payload(generation: u64, path: &WidePath, is_dir: bool) -> QuickLookPayload {
    let kind = classify_quicklook_kind(path, is_dir);
    let clean = strip_extended_prefix_string(path);
    let ext = file_ext_lower(path);
    let meta_info = query_file_meta(path);

    match kind {
        QuickLookKind::Folder => {
            let (items, truncated) = count_immediate_children(path, 10_000);
            let count_str = if truncated {
                "10,000+ items".to_string()
            } else if items == 1 {
                "1 item".to_string()
            } else {
                format!("{} items", format_thousands(items as u64))
            };
            let date_str = meta_info
                .as_ref()
                .map(|m| format_filetime_display(m.modified_ft))
                .unwrap_or_default();
            let footer = if date_str.is_empty() {
                format!("Folder   |   {count_str}")
            } else {
                format!("Folder   |   {count_str}   |   Modified {date_str}")
            };
            QuickLookPayload {
                generation,
                footer,
                content: PreviewContent::Info {
                    headline: path.display_name(),
                    subline: format!("{count_str}   •   {clean}"),
                },
            }
        }
        QuickLookKind::Image => {
            let cloud = meta_info
                .as_ref()
                .is_some_and(|m| is_cloud_or_offline_attrs(m.attrs));
            let size_bytes = meta_info.as_ref().map_or(0, |m| m.size);
            let date_str = meta_info
                .as_ref()
                .map(|m| format_filetime_display(m.modified_ft))
                .unwrap_or_default();

            if !cloud
                && size_bytes > 0
                && size_bytes <= 64 * 1024 * 1024
                && let Ok(wic) = create_wic_factory()
                && let Ok(Some((bmp, orig_w, orig_h))) =
                    decode_image_preview_with_factory(&wic, path, 1400, 900)
            {
                let mut parts = vec![
                    format!("{orig_w} × {orig_h}"),
                    format_human_bytes(size_bytes),
                ];
                if !date_str.is_empty() {
                    parts.push(date_str);
                }
                return QuickLookPayload {
                    generation,
                    footer: parts.join("   |   "),
                    content: PreviewContent::Image {
                        width: bmp.width,
                        height: bmp.height,
                        bgra: bmp.bgra,
                    },
                };
            }
            if let Ok(Some(bmp)) = decode_shell_thumbnail(path, 512, cloud) {
                let mut parts = vec![format_human_bytes(size_bytes)];
                if !date_str.is_empty() {
                    parts.push(date_str);
                }
                return QuickLookPayload {
                    generation,
                    footer: parts.join("   |   "),
                    content: PreviewContent::Image {
                        width: bmp.width,
                        height: bmp.height,
                        bgra: bmp.bgra,
                    },
                };
            }
            QuickLookPayload {
                generation,
                footer: format!("Image   |   {}", format_human_bytes(size_bytes)),
                content: PreviewContent::Info {
                    headline: path.display_name(),
                    subline: if cloud {
                        "Online-only cloud file — open to download and view.".to_string()
                    } else {
                        "Preview unavailable for this image.".to_string()
                    },
                },
            }
        }
        QuickLookKind::Text => {
            let cloud = meta_info
                .as_ref()
                .is_some_and(|m| is_cloud_or_offline_attrs(m.attrs));
            let size_bytes = meta_info.as_ref().map_or(0, |m| m.size);
            if !cloud && let Ok(mut file) = std::fs::File::open(path.to_os_string()) {
                let mut buf = vec![0u8; MAX_TEXT_PREVIEW_BYTES + 1];
                let mut read_total = 0usize;
                while read_total < buf.len() {
                    match file.read(&mut buf[read_total..]) {
                        Ok(0) => break,
                        Ok(n) => read_total += n,
                        Err(_) => break,
                    }
                }
                let truncated = read_total > MAX_TEXT_PREVIEW_BYTES;
                let slice = &buf[..read_total.min(MAX_TEXT_PREVIEW_BYTES)];
                if let Some((mut body, lines, encoding)) = decode_text_preview(slice) {
                    if truncated {
                        body.push_str("\r\n\r\n… (preview truncated at 256 KB)");
                    }
                    let footer = format!(
                        "{encoding}   |   {} lines   |   {}{}",
                        format_thousands(lines as u64),
                        format_human_bytes(size_bytes),
                        if truncated { " (truncated)" } else { "" }
                    );
                    return QuickLookPayload {
                        generation,
                        footer,
                        content: PreviewContent::Text { body },
                    };
                }
            }
            fallback_other_payload(generation, path, &ext, meta_info.as_ref())
        }
        QuickLookKind::Other => fallback_other_payload(generation, path, &ext, meta_info.as_ref()),
    }
}

fn fallback_other_payload(
    generation: u64,
    path: &WidePath,
    ext: &str,
    meta: Option<&FileMetaInfo>,
) -> QuickLookPayload {
    let cloud = meta.is_some_and(|m| is_cloud_or_offline_attrs(m.attrs));
    let size_bytes = meta.map_or(0, |m| m.size);
    let date_str = meta
        .map(|m| format_filetime_display(m.modified_ft))
        .unwrap_or_default();
    let type_label = if ext.is_empty() {
        "File".to_string()
    } else {
        format!("{} File", ext.trim_start_matches('.').to_ascii_uppercase())
    };
    let mut parts = vec![type_label.clone(), format_human_bytes(size_bytes)];
    if !date_str.is_empty() {
        parts.push(date_str);
    }
    let footer = parts.join("   |   ");
    if let Ok(Some(bmp)) = decode_shell_thumbnail(path, 512, cloud) {
        return QuickLookPayload {
            generation,
            footer,
            content: PreviewContent::Image {
                width: bmp.width,
                height: bmp.height,
                bgra: bmp.bgra,
            },
        };
    }
    QuickLookPayload {
        generation,
        footer,
        content: PreviewContent::Info {
            headline: path.display_name(),
            subline: format!(
                "{type_label}   •   {}   •   No inline preview available",
                format_human_bytes(size_bytes)
            ),
        },
    }
}

struct FileMetaInfo {
    size: u64,
    modified_ft: u64,
    attrs: u32,
}

fn query_file_meta(path: &WidePath) -> Option<FileMetaInfo> {
    let wide = path.to_extended_wide_z();
    let mut data = WIN32_FILE_ATTRIBUTE_DATA::default();
    let ok = unsafe {
        GetFileAttributesExW(
            PCWSTR(wide.as_ptr()),
            GetFileExInfoStandard,
            &mut data as *mut _ as *mut _,
        )
        .is_ok()
    };
    if !ok {
        return None;
    }
    Some(FileMetaInfo {
        size: ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64),
        modified_ft: ((data.ftLastWriteTime.dwHighDateTime as u64) << 32)
            | (data.ftLastWriteTime.dwLowDateTime as u64),
        attrs: data.dwFileAttributes,
    })
}

fn count_immediate_children(dir: &WidePath, limit: usize) -> (usize, bool) {
    let star = [b'*' as u16];
    let pattern = dir.join_child(&star).to_extended_wide_z();
    let mut find = WIN32_FIND_DATAW::default();
    let Ok(handle) = (unsafe { FindFirstFileW(PCWSTR(pattern.as_ptr()), &mut find) }) else {
        return (0, false);
    };
    let mut count = 0usize;
    let mut truncated = false;
    loop {
        let len = find
            .cFileName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(find.cFileName.len());
        let name = &find.cFileName[..len];
        let is_dot = name == [b'.' as u16] || name == [b'.' as u16, b'.' as u16];
        if !is_dot && !name.is_empty() {
            count += 1;
            if count >= limit {
                truncated = true;
                break;
            }
        }
        let _ = FILE_ATTRIBUTE_DIRECTORY;
        if unsafe { FindNextFileW(handle, &mut find) }.is_err() {
            break;
        }
    }
    unsafe {
        let _ = FindClose(handle);
    }
    (count, truncated)
}

fn format_filetime_display(ft_u64: u64) -> String {
    if ft_u64 == 0 {
        return String::new();
    }
    let ft = FILETIME {
        dwLowDateTime: ft_u64 as u32,
        dwHighDateTime: (ft_u64 >> 32) as u32,
    };
    let mut local_ft = FILETIME::default();
    let mut st = SYSTEMTIME::default();
    let ok = unsafe {
        FileTimeToLocalFileTime(&ft, &mut local_ft).is_ok()
            && FileTimeToSystemTime(&local_ft, &mut st).is_ok()
    };
    if !ok {
        return String::new();
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute
    )
}

fn format_human_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut val = bytes as f64;
    let mut u = 0usize;
    while val >= 1024.0 && u + 1 < UNITS.len() {
        val /= 1024.0;
        u += 1;
    }
    if val >= 100.0 {
        format!("{val:.0} {}", UNITS[u])
    } else if val >= 10.0 {
        format!("{val:.1} {}", UNITS[u])
    } else {
        format!("{val:.2} {}", UNITS[u])
    }
}

fn create_bgra_bitmap(width: u32, height: u32, bgra: &[u8]) -> Option<HBITMAP> {
    if width == 0 || height == 0 || bgra.len() != (width as usize) * (height as usize) * 4 {
        return None;
    }
    let screen_dc = unsafe { GetDC(None) };
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    let Ok(hb) =
        (unsafe { CreateDIBSection(Some(screen_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) })
    else {
        unsafe {
            ReleaseDC(None, screen_dc);
        }
        return None;
    };
    unsafe {
        ReleaseDC(None, screen_dc);
    }
    if hb.is_invalid() || bits.is_null() {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(hb.0));
        }
        return None;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits.cast::<u8>(), bgra.len());
    }
    Some(hb)
}

fn create_font(height: i32, weight: i32, face: &str) -> HFONT {
    let face_w = wide_z(face);
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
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
    }
}

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

struct ComAptGuard(bool);
impl Drop for ComAptGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn register_quicklook_class() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let hinst: HINSTANCE =
            unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
        let cls = wide_z(QUICKLOOK_CLASS);
        let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(quicklook_wndproc),
            hInstance: hinst,
            hCursor: cursor,
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassExW(&wc);
        }
    });
}

unsafe extern "system" fn quicklook_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<QuickLookInner>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &*ptr };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            state.borrow().layout_controls();
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            {
                let mut st = state.borrow_mut();
                st.dpi = new_dpi.max(96);
                st.rebuild_fonts();
                st.layout_controls();
            }
            let suggested = unsafe { &*(lparam.0 as *const RECT) };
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
            LRESULT(0)
        }
        WM_APP_QUICKLOOK_READY => {
            let payload = {
                let st = state.borrow();
                st.pending_payload.lock().ok().and_then(|mut g| g.take())
            };
            if let Some(p) = payload {
                state.borrow_mut().apply_payload(p);
            }
            LRESULT(0)
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
            let st = state.borrow();
            let hdc = HDC(wparam.0 as *mut _);
            let ctrl = HWND(lparam.0 as *mut _);
            if ctrl == st.hwnd_text {
                unsafe {
                    SetTextColor(hdc, st.palette.text);
                    SetBkColor(hdc, st.palette.input_bg);
                }
                LRESULT(st.brush_input.0 as isize)
            } else {
                unsafe {
                    SetTextColor(hdc, st.palette.text);
                    SetBkColor(hdc, st.palette.page);
                }
                LRESULT(st.brush_page.0 as isize)
            }
        }
        WM_CTLCOLORBTN => {
            let st = state.borrow();
            unsafe {
                SetBkColor(HDC(wparam.0 as *mut _), st.palette.bar);
            }
            LRESULT(st.brush_bar.0 as isize)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as u16;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u16;
            if code == BN_CLICKED as u16 {
                let owner = state.borrow().owner;
                if id == ID_QL_OPEN {
                    unsafe {
                        let _ =
                            PostMessageW(Some(owner), WM_APP_QUICKLOOK_OPEN, WPARAM(0), LPARAM(0));
                    }
                    return LRESULT(0);
                } else if id == ID_QL_CLOSE {
                    unsafe {
                        let _ =
                            PostMessageW(Some(owner), WM_APP_QUICKLOOK_CLOSE, WPARAM(0), LPARAM(0));
                    }
                    return LRESULT(0);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CLOSE => {
            let owner = state.borrow().owner;
            unsafe {
                let _ = PostMessageW(Some(owner), WM_APP_QUICKLOOK_CLOSE, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
            let hdc = unsafe { windows::Win32::Graphics::Gdi::BeginPaint(hwnd, &mut ps) };
            let st = state.borrow();
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut rc);
            }
            let fh = st.footer_height();
            let canvas = RECT {
                left: 0,
                top: 0,
                right: rc.right,
                bottom: (rc.bottom - fh).max(0),
            };
            let div_rc = RECT {
                left: 0,
                top: canvas.bottom,
                right: rc.right,
                bottom: (canvas.bottom + 1).min(rc.bottom),
            };
            let footer_rc = RECT {
                left: 0,
                top: div_rc.bottom,
                right: rc.right,
                bottom: rc.bottom,
            };

            unsafe {
                FillRect(hdc, &canvas, st.brush_page);
                FillRect(hdc, &div_rc, st.brush_divider);
                FillRect(hdc, &footer_rc, st.brush_bar);
                SetBkMode(hdc, TRANSPARENT);
            }

            if st.loading {
                unsafe {
                    SelectObject(hdc, HGDIOBJ(st.font_ui.0));
                    SetTextColor(hdc, st.palette.secondary);
                    let mut trc = canvas;
                    let mut w = wide_z("Loading preview…");
                    w.pop();
                    DrawTextW(
                        hdc,
                        &mut w,
                        &mut trc,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                    );
                }
            } else if let Some((hb, iw, ih)) = st.current_hbmp {
                let dst = fit_preview_rect(canvas, iw, ih, st.scale(16));
                unsafe {
                    let mem = CreateCompatibleDC(Some(hdc));
                    if !mem.is_invalid() {
                        let old = SelectObject(mem, HGDIOBJ(hb.0));
                        let _ = SetStretchBltMode(hdc, HALFTONE);
                        let _ = SetBrushOrgEx(hdc, 0, 0, None);
                        let _ = StretchBlt(
                            hdc,
                            dst.left,
                            dst.top,
                            dst.right - dst.left,
                            dst.bottom - dst.top,
                            Some(mem),
                            0,
                            0,
                            iw as i32,
                            ih as i32,
                            SRCCOPY,
                        );
                        let _ = SelectObject(mem, old);
                        let _ = DeleteDC(mem);
                    }
                    let frame = RECT {
                        left: dst.left - 1,
                        top: dst.top - 1,
                        right: dst.right + 1,
                        bottom: dst.bottom + 1,
                    };
                    FrameRect(hdc, &frame, st.brush_divider);
                }
            } else if !st.current_text_active && !st.headline.is_empty() {
                let pad = st.scale(24);
                let cy = (canvas.top + canvas.bottom) / 2;
                let mut hrc = RECT {
                    left: canvas.left + pad,
                    top: cy - st.scale(28),
                    right: canvas.right - pad,
                    bottom: cy,
                };
                let mut src = RECT {
                    left: canvas.left + pad,
                    top: cy + st.scale(6),
                    right: canvas.right - pad,
                    bottom: cy + st.scale(34),
                };
                unsafe {
                    SelectObject(hdc, HGDIOBJ(st.font_title.0));
                    SetTextColor(hdc, st.palette.text);
                    let mut hw: Vec<u16> = st.headline.encode_utf16().collect();
                    DrawTextW(
                        hdc,
                        &mut hw,
                        &mut hrc,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                    );
                    if !st.subline.is_empty() {
                        SelectObject(hdc, HGDIOBJ(st.font_ui.0));
                        SetTextColor(hdc, st.palette.secondary);
                        let mut sw: Vec<u16> = st.subline.encode_utf16().collect();
                        DrawTextW(
                            hdc,
                            &mut sw,
                            &mut src,
                            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                        );
                    }
                }
            }

            let pad = st.scale(14);
            let reserve_btns = st.scale(132 + 84 + 28);
            let mut frc = RECT {
                left: footer_rc.left + pad,
                top: footer_rc.top,
                right: (footer_rc.right - reserve_btns).max(footer_rc.left + pad + 20),
                bottom: footer_rc.bottom,
            };
            unsafe {
                SelectObject(hdc, HGDIOBJ(st.font_ui.0));
                SetTextColor(hdc, st.palette.secondary);
                let mut fw: Vec<u16> = st.footer_text.encode_utf16().collect();
                DrawTextW(
                    hdc,
                    &mut fw,
                    &mut frc,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                );
                let _ = windows::Win32::Graphics::Gdi::EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Rc::from_raw(ptr));
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quicklook_classifies_images_text_folders_and_other() {
        assert_eq!(
            classify_quicklook_kind(&WidePath::from_str_lossless(r"C:\a\shot.PNG"), false),
            QuickLookKind::Image
        );
        assert_eq!(
            classify_quicklook_kind(&WidePath::from_str_lossless(r"C:\a\main.rs"), false),
            QuickLookKind::Text
        );
        assert_eq!(
            classify_quicklook_kind(&WidePath::from_str_lossless(r"C:\a\README"), false),
            QuickLookKind::Text
        );
        assert_eq!(
            classify_quicklook_kind(&WidePath::from_str_lossless(r"C:\a\docs"), true),
            QuickLookKind::Folder
        );
        assert_eq!(
            classify_quicklook_kind(&WidePath::from_str_lossless(r"C:\a\movie.mp4"), false),
            QuickLookKind::Other
        );
    }

    #[test]
    fn decode_text_preview_handles_utf8_utf16_and_rejects_binary() {
        let (txt, lines, enc) =
            decode_text_preview(b"\xEF\xBB\xBFline1\nline2\r\nline3").expect("utf8");
        assert_eq!(enc, "UTF-8");
        assert_eq!(lines, 3);
        assert_eq!(txt, "line1\r\nline2\r\nline3");

        let mut u16_le = vec![0xFFu8, 0xFE];
        for u in "hi\nthere".encode_utf16() {
            u16_le.extend_from_slice(&u.to_le_bytes());
        }
        let (txt16, lines16, enc16) = decode_text_preview(&u16_le).expect("utf16");
        assert_eq!(enc16, "UTF-16 LE");
        assert_eq!(lines16, 2);
        assert_eq!(txt16, "hi\r\nthere");

        assert!(decode_text_preview(b"ELF\x00\x01\x02").is_none());
    }

    #[test]
    fn fit_preview_rect_preserves_aspect_without_upscaling() {
        let canvas = RECT {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        };
        let r1 = fit_preview_rect(canvas, 1600, 800, 20);
        assert_eq!(r1.right - r1.left, 760);
        assert_eq!(r1.bottom - r1.top, 380);

        let r2 = fit_preview_rect(canvas, 200, 100, 20);
        assert_eq!(r2.right - r2.left, 200);
        assert_eq!(r2.bottom - r2.top, 100);
        assert_eq!(r2.left, 300);
        assert_eq!(r2.top, 250);
    }
}
