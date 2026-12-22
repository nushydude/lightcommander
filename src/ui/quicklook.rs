use crate::fs::thumbs::{
    create_wic_factory, decode_image_preview_with_factory, decode_shell_thumbnail,
    is_cloud_or_offline_attrs, is_raster_thumbnail_ext,
};
use crate::jobs::{PathProbes, ProbeKey, ProbeStep};
use crate::model::location::WidePath;
use crate::settings::{center_and_clamp_dialog, center_and_clamp_dialog_in_work_area};
use crate::shell::companions::{file_ext_lower, is_lightpad_text_ext};
use crate::shell::file_ops::strip_extended_prefix_string;
use crate::ui::accessibility::focus_next_control;
use crate::ui::listview::format_thousands;
use crate::ui::quicklook_media::{PdfRenderResult, PdfSession, VideoPlayer};
use crate::ui::quicklook_render::{
    TextFormatKind, classify_text_format, format_duration_mmss, is_pdf_ext, is_video_ext,
    render_text_to_rtf,
};
use crate::ui::theme::{
    Palette, ThemeKind, apply_control_theme, apply_immersive_dark_titlebar, load_app_icon,
    read_text_scale_factor,
};
use std::cell::{Cell, RefCell};
use std::io::Read;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Once, OnceLock};
use std::thread;
use windows::Win32::Foundation::{
    FILETIME, HINSTANCE, HWND, LPARAM, LRESULT, RECT, SYSTEMTIME, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLACK_BRUSH, BitBlt, CLEARTYPE_QUALITY,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DIB_RGB_COLORS, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DeleteDC,
    DeleteObject, DrawTextW, FONT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FillRect,
    FrameRect, GetDC, GetMonitorInfoW, GetStockObject, HALFTONE, HBITMAP, HBRUSH, HDC, HFONT,
    HGDIOBJ, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, ReleaseDC,
    SRCCOPY, SelectObject, SetBkColor, SetBkMode, SetBrushOrgEx, SetStretchBltMode, SetTextColor,
    StretchBlt, TRANSPARENT,
};
use windows::Win32::Media::MediaFoundation::MFP_MEDIAPLAYER_STATE_PLAYING;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FileTimeToLocalFileTime, FindClose, FindFirstFileW, FindNextFileW,
    GetFileAttributesExW, GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA, WIN32_FIND_DATAW,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, LoadLibraryW};
use windows::Win32::System::Time::FileTimeToSystemTime;
use windows::Win32::UI::Controls::RichEdit::{
    EDITSTREAM, EM_SETBKGNDCOLOR, EM_STREAMIN, MSFTEDIT_CLASS, SF_RTF,
};
use windows::Win32::UI::Controls::{
    TB_ENDTRACK, TB_THUMBPOSITION, TB_THUMBTRACK, TBM_SETPOS, TBM_SETRANGEMAX, TBS_HORZ,
    TBS_NOTICKS, TRACKBAR_CLASSW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetKeyState, SetFocus, VIRTUAL_KEY, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_LEFT,
    VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BN_CLICKED, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CS_DBLCLKS, CreateWindowExW, DefWindowProcW,
    DestroyWindow, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, GWLP_USERDATA, GetClientRect,
    GetDlgCtrlID, GetWindowLongPtrW, GetWindowRect, HMENU, IDC_ARROW, IsIconic, IsZoomed,
    KillTimer, LoadCursorW, PostMessageW, RegisterClassExW, SB_ENDSCROLL, SB_TOP, SW_HIDE, SW_SHOW,
    SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetTimer, SetWindowLongPtrW,
    SetWindowPos, SetWindowTextW, ShowWindow, WM_APP, WM_CLOSE, WM_COMMAND, WM_CTLCOLORBTN,
    WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DPICHANGED, WM_ERASEBKGND, WM_HSCROLL, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_MOUSEWHEEL, WM_MOVE, WM_NCDESTROY, WM_PAINT, WM_SETFONT, WM_SIZE, WM_TIMER,
    WM_VSCROLL, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_OVERLAPPEDWINDOW,
    WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

const TBM_GETPOS_MSG: u32 = 1024; // WM_USER
const EM_SETSEL_MSG: u32 = 177;

const WM_APP_QUICKLOOK_READY: u32 = WM_APP + 70;
pub const WM_APP_QUICKLOOK_STEP: u32 = WM_APP + 71;
pub const WM_APP_QUICKLOOK_OPEN: u32 = WM_APP + 72;
pub const WM_APP_QUICKLOOK_CLOSE: u32 = WM_APP + 73;
const WM_APP_QUICKLOOK_PDF_META: u32 = WM_APP + 74;

const ID_QL_TEXT: usize = 2601;
const ID_QL_OPEN: u16 = 2602;
const ID_QL_CLOSE: u16 = 2603;
const ID_QL_RICH: usize = 2604;
const ID_QL_TOGGLE_VIEW: u16 = 2605;
const ID_QL_PDF_PREV: u16 = 2606;
const ID_QL_PDF_NEXT: u16 = 2607;
const ID_QL_VIDEO_HOST: usize = 2608;
const ID_QL_VIDEO_PLAY: u16 = 2609;
const ID_QL_VIDEO_MUTE: u16 = 2610;
const ID_QL_VIDEO_SCRUB: usize = 2611;
const IDT_QL_VIDEO_TIMER: usize = 2620;

const MAX_TEXT_PREVIEW_BYTES: usize = 256 * 1024;
const QUICKLOOK_CLASS: &str = "LightCommanderQuickLookWnd";
const QUICKLOOK_VIDEO_CLASS: &str = "LightCommanderQlVideoHost";
static LAST_QUICKLOOK_BOUNDS: Mutex<Option<RECT>> = Mutex::new(None);
static MSFTEDIT_LOADED: OnceLock<bool> = OnceLock::new();

fn remember_quicklook_bounds(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        if IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() {
            return;
        }
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_ok()
            && rc.right - rc.left >= 240
            && rc.bottom - rc.top >= 180
            && let Ok(mut g) = LAST_QUICKLOOK_BOUNDS.lock()
        {
            *g = Some(rc);
        }
    }
}

fn saved_quicklook_bounds(owner: HWND, default_w: i32, default_h: i32) -> RECT {
    if let Ok(g) = LAST_QUICKLOOK_BOUNDS.lock()
        && let Some(saved) = *g
    {
        let w = (saved.right - saved.left).max(240);
        let h = (saved.bottom - saved.top).max(180);
        let mon = unsafe { MonitorFromRect(&saved, MONITOR_DEFAULTTONEAREST) };
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(mon, &mut mi).as_bool() } {
            let work = mi.rcWork;
            let cw = w.min((work.right - work.left).max(240));
            let ch = h.min((work.bottom - work.top).max(180));
            let x = saved.left.clamp(work.left, work.right - cw);
            let y = saved.top.clamp(work.top, work.bottom - ch);
            return RECT {
                left: x,
                top: y,
                right: x + cw,
                bottom: y + ch,
            };
        }
        return center_and_clamp_dialog_in_work_area(
            None,
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            w,
            h,
        );
    }
    center_and_clamp_dialog(owner, default_w, default_h)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickLookKind {
    Image,
    Text,
    Pdf,
    Video,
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
    if is_pdf_ext(clean) {
        return QuickLookKind::Pdf;
    }
    if is_video_ext(clean) {
        return QuickLookKind::Video;
    }
    if is_raster_thumbnail_ext(clean) || clean == "ico" {
        return QuickLookKind::Image;
    }
    if is_lightpad_text_ext(&ext)
        || EXTRA_TEXT_EXTS.contains(&clean)
        || classify_text_format(clean) != TextFormatKind::Plain
    {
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

#[cfg(test)]
pub fn decode_text_preview(bytes: &[u8]) -> Option<(String, usize, &'static str)> {
    decode_text_preview_with_cap(bytes, false)
}

/// Decode a text preview slice, trimming only incomplete trailing UTF-8 bytes or
/// unpaired UTF-16 high surrogates when `truncated` is true (at the 256 KiB cap).
/// Falls back to Windows-1252 with an explicit `(assumed)` label for non-UTF-8 text
/// while retaining binary NUL and binary-plist (`bplist00`) rejection.
pub fn decode_text_preview_with_cap(
    bytes: &[u8],
    truncated: bool,
) -> Option<(String, usize, &'static str)> {
    if bytes.is_empty() {
        return Some((String::new(), 0, "UTF-8 (empty)"));
    }
    if bytes.starts_with(b"bplist00") {
        return None;
    }
    let (raw_text, encoding) = if bytes.starts_with(&[0xFF, 0xFE]) {
        let mut units = Vec::with_capacity((bytes.len() - 2) / 2);
        for chunk in bytes[2..].as_chunks::<2>().0 {
            units.push(u16::from_le_bytes(*chunk));
        }
        if truncated
            && units
                .last()
                .is_some_and(|&u| (0xD800..=0xDBFF).contains(&u))
        {
            units.pop();
        }
        (String::from_utf16_lossy(&units), "UTF-16 LE")
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        let mut units = Vec::with_capacity((bytes.len() - 2) / 2);
        for chunk in bytes[2..].as_chunks::<2>().0 {
            units.push(u16::from_be_bytes(*chunk));
        }
        if truncated
            && units
                .last()
                .is_some_and(|&u| (0xD800..=0xDBFF).contains(&u))
        {
            units.pop();
        }
        (String::from_utf16_lossy(&units), "UTF-16 BE")
    } else {
        let probe_len = bytes.len().min(8192);
        if bytes[..probe_len].contains(&0) {
            return None;
        }
        let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        let trimmed_body = if truncated {
            trim_incomplete_trailing_utf8(body)
        } else {
            body
        };
        match std::str::from_utf8(trimmed_body) {
            Ok(valid) => (valid.to_string(), "UTF-8"),
            Err(_) => (decode_windows_1252(body), "Windows-1252 (assumed)"),
        }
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

fn trim_incomplete_trailing_utf8(bytes: &[u8]) -> &[u8] {
    if bytes.is_empty() {
        return bytes;
    }
    let len = bytes.len();
    // Inspect at most the last 3 bytes for a truncated multi-byte UTF-8 sequence.
    let mut start = len.saturating_sub(3);
    while start < len {
        let b = bytes[start];
        let expected_len = if b < 0x80 {
            1
        } else if (0xC2..=0xDF).contains(&b) {
            2
        } else if (0xE0..=0xEF).contains(&b) {
            3
        } else if (0xF0..=0xF4).contains(&b) {
            4
        } else {
            // Continuation byte or invalid lead byte — keep scanning forward.
            start += 1;
            continue;
        };
        let avail = len - start;
        if avail < expected_len && bytes[start + 1..].iter().all(|&c| (c & 0xC0) == 0x80) {
            return &bytes[..start];
        }
        start += 1;
    }
    bytes
}

fn decode_windows_1252(bytes: &[u8]) -> String {
    const CP1252_HIGH: [char; 32] = [
        '\u{20AC}', '\u{FFFD}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{FFFD}',
        '\u{017D}', '\u{FFFD}', '\u{FFFD}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}',
        '\u{2022}', '\u{2013}', '\u{2014}', '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}',
        '\u{0153}', '\u{FFFD}', '\u{017E}', '\u{0178}',
    ];
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if (0x80..=0x9F).contains(&b) {
            out.push(CP1252_HIGH[(b - 0x80) as usize]);
        } else {
            out.push(b as char);
        }
    }
    out
}

/// Composite premultiplied 32bpp PBGRA pixels over an opaque Win32 `COLORREF` background.
/// Preserves fully opaque pixels (`a == 255`) unchanged and eliminates black fill / dark
/// fringes on transparent PNG and ICO previews in both fit and 1:1 zoom modes.
pub fn composite_pbgra_over_colorref(
    bgra: &[u8],
    bg: windows::Win32::Foundation::COLORREF,
) -> Vec<u8> {
    let bg_r = bg.0 & 0xFF;
    let bg_g = (bg.0 >> 8) & 0xFF;
    let bg_b = (bg.0 >> 16) & 0xFF;
    let mut out = Vec::with_capacity(bgra.len());
    for px in bgra.as_chunks::<4>().0 {
        let a = px[3] as u32;
        if a == 255 {
            out.extend_from_slice(px);
        } else if a == 0 {
            out.push(bg_b as u8);
            out.push(bg_g as u8);
            out.push(bg_r as u8);
            out.push(255);
        } else {
            let inv = 255 - a;
            let b = (px[0] as u32 + ((bg_b * inv + 127) / 255)).min(255) as u8;
            let g = (px[1] as u32 + ((bg_g * inv + 127) / 255)).min(255) as u8;
            let r = (px[2] as u32 + ((bg_r * inv + 127) / 255)).min(255) as u8;
            out.push(b);
            out.push(g);
            out.push(r);
            out.push(255);
        }
    }
    out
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
        original_size: Option<(u32, u32)>,
        is_shell_thumbnail: bool,
        bgra: Vec<u8>,
    },
    PdfPage {
        page_index: u32,
        page_count: u32,
        width: u32,
        height: u32,
        bgra: Arc<Vec<u8>>,
    },
    Text {
        body: String,
        format: TextFormatKind,
        /// Rendered view of `body` in the request's palette; empty for plain text.
        rtf: String,
        style_rev: u64,
    },
    /// New rendered view of the text already on screen, after a palette or text-scale change.
    RestyledText {
        rtf: String,
    },
    Video {
        path: WidePath,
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
    /// Bumped with every palette change, so RTF built for an older palette is recognised.
    style_rev: u64,
    dpi: u32,
    font_ui: HFONT,
    font_title: HFONT,
    font_mono: HFONT,
    brush_page: HBRUSH,
    brush_bar: HBRUSH,
    brush_input: HBRUSH,
    brush_divider: HBRUSH,
    hwnd_text: HWND,
    hwnd_rich: Option<HWND>,
    hwnd_video_host: HWND,
    btn_toggle_view: HWND,
    btn_pdf_prev: HWND,
    btn_pdf_next: HWND,
    btn_video_play: HWND,
    hwnd_video_scrub: HWND,
    btn_video_mute: HWND,
    btn_open: HWND,
    btn_close: HWND,
    gen_counter: Arc<AtomicU64>,
    pending_payload: Arc<Mutex<Option<QuickLookPayload>>>,
    worker: QuickLookWorker,
    current_hbmp: Option<(HBITMAP, u32, u32)>,
    preview_original_size: Option<(u32, u32)>,
    preview_is_shell_thumb: bool,
    zoom_actual_size: bool,
    current_text_active: bool,
    text_raw: String,
    text_rtf: String,
    text_format: TextFormatKind,
    text_rendered_mode: bool,
    probes: Arc<PathProbes>,
    /// Answer of the lookup for the PDF of that generation.
    pdf_meta: PdfMetaSlot,
    pdf_path: Option<WidePath>,
    pdf_page_index: u32,
    pdf_page_count: u32,
    pdf_session: Option<PdfSession>,
    video_player: Option<VideoPlayer>,
    video_active: bool,
    video_duration_100ns: i64,
    video_pos_100ns: i64,
    video_scrubbing: bool,
    headline: String,
    subline: String,
    footer_text: String,
    loading: bool,
}

impl Drop for QuickLookInner {
    fn drop(&mut self) {
        self.stop_pdf();
        self.stop_video();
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

    fn stop_pdf(&mut self) {
        if let Some(session) = self.pdf_session.take() {
            session.shutdown();
        }
    }

    fn pdf_render_edge(&self) -> u32 {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        let w = (rc.right - rc.left).max(0);
        let h = (rc.bottom - rc.top - self.footer_height()).max(0);
        (w.max(h) as u32).clamp(900, 1440)
    }

    fn stop_video(&mut self) {
        unsafe {
            if !self.hwnd.0.is_null() {
                let _ = KillTimer(Some(self.hwnd), IDT_QL_VIDEO_TIMER);
            }
        }
        if let Some(player) = self.video_player.take() {
            player.shutdown();
        }
        self.video_active = false;
        self.video_duration_100ns = 0;
        self.video_pos_100ns = 0;
        self.video_scrubbing = false;
        unsafe {
            let _ = ShowWindow(self.hwnd_video_host, SW_HIDE);
            let _ = ShowWindow(self.btn_video_play, SW_HIDE);
            let _ = ShowWindow(self.hwnd_video_scrub, SW_HIDE);
            let _ = ShowWindow(self.btn_video_mute, SW_HIDE);
        }
    }

    fn scale(&self, dip: i32) -> i32 {
        (dip * self.dpi as i32) / 96
    }

    fn footer_height(&self) -> i32 {
        self.scale(48)
    }

    fn video_bar_height(&self) -> i32 {
        self.scale(38)
    }

    fn video_time_rect(&self, client: &RECT) -> RECT {
        let fh = self.footer_height();
        let vbh = self.video_bar_height();
        let bar_top = (client.bottom - fh - vbh).max(0);
        let pad = self.scale(14);
        let mute_w = self.scale(68);
        let time_w = self.scale(108);
        let mute_x = client.right - pad - mute_w;
        let time_right = mute_x - self.scale(8);
        RECT {
            left: (time_right - time_w).max(pad),
            top: bar_top,
            right: time_right.max(pad),
            bottom: (client.bottom - fh).max(bar_top),
        }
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
        let toggle_w = self.scale(116);
        let nav_w = self.scale(76);
        let btn_h = self.scale(28);
        let btn_y = h - fh + (fh - btn_h) / 2;
        let close_x = w - pad - close_w;
        let open_x = close_x - self.scale(8) - btn_w;
        let toggle_x = open_x - self.scale(8) - toggle_w;
        let next_x = open_x - self.scale(8) - nav_w;
        let prev_x = next_x - self.scale(6) - nav_w;

        let vbh = self.video_bar_height();
        let canvas_h = (h - fh).max(40);
        let video_host_h = (canvas_h - vbh).max(40);
        let vbar_y = canvas_h - vbh + (vbh - btn_h) / 2;
        let play_w = self.scale(72);
        let mute_w = self.scale(68);
        let time_w = self.scale(114);
        let scrub_x = pad + play_w + self.scale(10);
        let scrub_right =
            (w - pad - mute_w - self.scale(8) - time_w - self.scale(8)).max(scrub_x + 40);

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
                self.btn_toggle_view,
                None,
                toggle_x,
                btn_y,
                toggle_w,
                btn_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = SetWindowPos(
                self.btn_pdf_prev,
                None,
                prev_x,
                btn_y,
                nav_w,
                btn_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = SetWindowPos(
                self.btn_pdf_next,
                None,
                next_x,
                btn_y,
                nav_w,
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
            if let Some(hrich) = self.hwnd_rich {
                let _ = SetWindowPos(
                    hrich,
                    None,
                    pad,
                    pad,
                    (w - pad * 2).max(40),
                    (h - fh - pad * 2).max(40),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let _ = SetWindowPos(
                self.hwnd_video_host,
                None,
                0,
                0,
                w,
                video_host_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = SetWindowPos(
                self.btn_video_play,
                None,
                pad,
                vbar_y,
                play_w,
                btn_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = SetWindowPos(
                self.hwnd_video_scrub,
                None,
                scrub_x,
                vbar_y + self.scale(2),
                (scrub_right - scrub_x).max(40),
                btn_h - self.scale(4),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = SetWindowPos(
                self.btn_video_mute,
                None,
                w - pad - mute_w,
                vbar_y,
                mute_w,
                btn_h,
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
        let text_scale = read_text_scale_factor();
        let dpi = self.dpi;
        let sf = |dip: i32| {
            let px = ((dip * dpi as i32 + 48) / 96).max(1);
            ((px * text_scale as i32 + 50) / 100).max(1)
        };
        self.font_ui = create_font(-sf(13), 400, "Segoe UI");
        self.font_title = create_font(-sf(16), 600, "Segoe UI");
        self.font_mono = create_font(-sf(13), 400, "Consolas");
        unsafe {
            let _ = SendMessageW(
                self.hwnd_text,
                WM_SETFONT,
                Some(WPARAM(self.font_mono.0 as usize)),
                Some(LPARAM(1)),
            );
            for ctrl in [
                self.btn_open,
                self.btn_close,
                self.btn_toggle_view,
                self.btn_pdf_prev,
                self.btn_pdf_next,
                self.btn_video_play,
                self.btn_video_mute,
            ] {
                let _ = SendMessageW(
                    ctrl,
                    WM_SETFONT,
                    Some(WPARAM(self.font_ui.0 as usize)),
                    Some(LPARAM(1)),
                );
            }
        }
    }

    fn sync_text_view(&self) {
        let show_rendered = self.text_rendered_mode
            && self.text_format != TextFormatKind::Plain
            && self.hwnd_rich.is_some();
        let show_toggle = self.text_format != TextFormatKind::Plain && self.hwnd_rich.is_some();
        if show_rendered && let Some(hrich) = self.hwnd_rich {
            unsafe {
                let _ = SendMessageW(
                    hrich,
                    EM_SETBKGNDCOLOR,
                    Some(WPARAM(0)),
                    Some(LPARAM(self.palette.input_bg.0 as isize)),
                );
            }
            stream_rtf_into_richedit(hrich, &self.text_rtf);
            unsafe {
                let _ = SendMessageW(hrich, EM_SETSEL_MSG, Some(WPARAM(0)), Some(LPARAM(0)));
                let _ = SendMessageW(hrich, WM_VSCROLL, Some(WPARAM(SB_TOP.0 as usize)), None);
                let _ = ShowWindow(self.hwnd_text, SW_HIDE);
                let _ = ShowWindow(hrich, SW_SHOW);
            }
        } else {
            let w = wide_z(&self.text_raw);
            unsafe {
                if let Some(hrich) = self.hwnd_rich {
                    let _ = ShowWindow(hrich, SW_HIDE);
                }
                let _ = SetWindowTextW(self.hwnd_text, PCWSTR(w.as_ptr()));
                let _ = ShowWindow(self.hwnd_text, SW_SHOW);
            }
        }
        if show_toggle {
            let label = if show_rendered {
                "Raw (R)"
            } else {
                "Rendered (R)"
            };
            let w = wide_z(label);
            unsafe {
                let _ = SetWindowTextW(self.btn_toggle_view, PCWSTR(w.as_ptr()));
                let _ = ShowWindow(self.btn_toggle_view, SW_SHOW);
            }
        } else {
            unsafe {
                let _ = ShowWindow(self.btn_toggle_view, SW_HIDE);
            }
        }
    }

    /// Rebuild the rendered view of the current text in the worker. The new generation
    /// drops any older rebuild still in flight.
    fn request_restyle(&self) {
        let generation = self.gen_counter.fetch_add(1, Ordering::AcqRel) + 1;
        self.worker.submit(QuickLookRequest {
            gen_counter: Arc::clone(&self.gen_counter),
            pending_payload: Arc::clone(&self.pending_payload),
            hwnd_raw: self.hwnd.0 as isize,
            generation,
            palette: self.palette,
            style_rev: self.style_rev,
            job: QuickLookJob::Restyle {
                body: self.text_raw.clone(),
                format: self.text_format,
            },
        });
    }

    fn hide_all_mode_controls(&self, keep_pdf_nav: bool) {
        unsafe {
            let _ = ShowWindow(self.hwnd_text, SW_HIDE);
            if let Some(hrich) = self.hwnd_rich {
                let _ = ShowWindow(hrich, SW_HIDE);
            }
            let _ = ShowWindow(self.btn_toggle_view, SW_HIDE);
            if !keep_pdf_nav {
                let _ = ShowWindow(self.btn_pdf_prev, SW_HIDE);
                let _ = ShowWindow(self.btn_pdf_next, SW_HIDE);
            }
            let _ = ShowWindow(self.hwnd_video_host, SW_HIDE);
            let _ = ShowWindow(self.btn_video_play, SW_HIDE);
            let _ = ShowWindow(self.hwnd_video_scrub, SW_HIDE);
            let _ = ShowWindow(self.btn_video_mute, SW_HIDE);
        }
    }

    fn apply_payload(&mut self, payload: QuickLookPayload) -> bool {
        if payload.generation != self.gen_counter.load(Ordering::Acquire) {
            return false;
        }
        if let PreviewContent::RestyledText { rtf } = payload.content {
            self.text_rtf = rtf;
            if self.text_rendered_mode {
                self.sync_text_view();
            }
            return true;
        }
        self.loading = false;
        self.footer_text = payload.footer;
        self.clear_bitmap();
        self.stop_video();
        let keep_pdf_nav = matches!(
            payload.content,
            PreviewContent::PdfPage { page_count, .. } if page_count > 1
        );
        self.hide_all_mode_controls(keep_pdf_nav);

        match payload.content {
            PreviewContent::Image {
                width,
                height,
                original_size,
                is_shell_thumbnail,
                bgra,
            } => {
                self.current_text_active = false;
                self.pdf_page_count = 0;
                self.preview_original_size = original_size;
                self.preview_is_shell_thumb = is_shell_thumbnail;
                let composited = composite_pbgra_over_colorref(&bgra, self.palette.page);
                if let Some(hb) = create_bgra_bitmap(width, height, &composited) {
                    self.current_hbmp = Some((hb, width, height));
                    self.headline.clear();
                    self.subline.clear();
                } else {
                    self.headline = "Unable to render image".to_string();
                    self.subline.clear();
                }
            }
            PreviewContent::PdfPage {
                page_index,
                page_count,
                width,
                height,
                bgra,
            } => {
                self.current_text_active = false;
                self.pdf_page_index = page_index;
                self.pdf_page_count = page_count;
                self.preview_original_size = Some((width, height));
                self.preview_is_shell_thumb = false;
                let composited = composite_pbgra_over_colorref(&bgra, self.palette.page);
                if let Some(hb) = create_bgra_bitmap(width, height, &composited) {
                    self.current_hbmp = Some((hb, width, height));
                    self.headline.clear();
                    self.subline.clear();
                } else {
                    self.headline = "Unable to render PDF page".to_string();
                    self.subline.clear();
                }
                if page_count > 1 {
                    unsafe {
                        let _ = ShowWindow(self.btn_pdf_prev, SW_SHOW);
                        let _ = ShowWindow(self.btn_pdf_next, SW_SHOW);
                        let _ = EnableWindow(self.btn_pdf_prev, page_index > 0);
                        let _ = EnableWindow(self.btn_pdf_next, page_index + 1 < page_count);
                    }
                }
            }
            // Handled above, before the current view is torn down.
            PreviewContent::RestyledText { .. } => {}
            PreviewContent::Text {
                body,
                format,
                rtf,
                style_rev,
            } => {
                self.current_text_active = true;
                self.pdf_page_count = 0;
                self.text_raw = body;
                self.text_rtf = rtf;
                self.text_format = format;
                self.text_rendered_mode =
                    format != TextFormatKind::Plain && self.hwnd_rich.is_some();
                self.headline.clear();
                self.subline.clear();
                self.sync_text_view();
                // The palette changed while this preview was loading.
                if format != TextFormatKind::Plain && style_rev != self.style_rev {
                    self.request_restyle();
                }
            }
            PreviewContent::Video { path } => {
                self.current_text_active = false;
                self.pdf_page_count = 0;
                self.layout_controls();
                unsafe {
                    let _ = ShowWindow(self.hwnd_video_host, SW_SHOW);
                }
                match VideoPlayer::open(self.hwnd_video_host, &path) {
                    Ok(player) => {
                        player.update_video();
                        let dur = player.duration_100ns().unwrap_or(0);
                        let play_lbl = wide_z("Pause");
                        let mute_lbl = wide_z(if player.is_muted() { "Unmute" } else { "Mute" });
                        self.video_duration_100ns = dur;
                        self.video_pos_100ns = 0;
                        self.video_active = true;
                        self.video_player = Some(player);
                        self.headline.clear();
                        self.subline.clear();
                        unsafe {
                            let _ = SendMessageW(
                                self.hwnd_video_scrub,
                                TBM_SETRANGEMAX,
                                Some(WPARAM(1)),
                                Some(LPARAM(1000)),
                            );
                            let _ = SendMessageW(
                                self.hwnd_video_scrub,
                                TBM_SETPOS,
                                Some(WPARAM(1)),
                                Some(LPARAM(0)),
                            );
                            let _ = SetWindowTextW(self.btn_video_play, PCWSTR(play_lbl.as_ptr()));
                            let _ = SetWindowTextW(self.btn_video_mute, PCWSTR(mute_lbl.as_ptr()));
                            let _ = ShowWindow(self.btn_video_play, SW_SHOW);
                            let _ = ShowWindow(self.hwnd_video_scrub, SW_SHOW);
                            let _ = ShowWindow(self.btn_video_mute, SW_SHOW);
                            SetTimer(Some(self.hwnd), IDT_QL_VIDEO_TIMER, 250, None);
                        }
                    }
                    Err(err) => {
                        unsafe {
                            let _ = ShowWindow(self.hwnd_video_host, SW_HIDE);
                        }
                        self.headline = path.display_name();
                        self.subline = err;
                    }
                }
            }
            PreviewContent::Info { headline, subline } => {
                self.current_text_active = false;
                self.pdf_page_count = 0;
                self.headline = headline;
                self.subline = subline;
            }
        }
        true
    }
}

fn ensure_msftedit_loaded() -> bool {
    *MSFTEDIT_LOADED.get_or_init(|| unsafe { LoadLibraryW(w!("Msftedit.dll")).is_ok() })
}

struct RtfStreamState<'a> {
    bytes: &'a [u8],
    pos: usize,
}

unsafe extern "system" fn rtf_stream_in_cb(
    dwcookie: usize,
    pbbuff: *mut u8,
    cb: i32,
    pcb: *mut i32,
) -> u32 {
    if dwcookie == 0 || cb < 0 {
        return 1;
    }
    let st = unsafe { &mut *(dwcookie as *mut RtfStreamState<'_>) };
    let rem = st.bytes.len().saturating_sub(st.pos);
    let take = rem.min(cb as usize);
    if take > 0 && !pbbuff.is_null() {
        unsafe {
            std::ptr::copy_nonoverlapping(st.bytes[st.pos..].as_ptr(), pbbuff, take);
        }
        st.pos += take;
    }
    if !pcb.is_null() {
        unsafe {
            *pcb = take as i32;
        }
    }
    0
}

fn stream_rtf_into_richedit(hwnd_rich: HWND, rtf: &str) {
    let mut state = RtfStreamState {
        bytes: rtf.as_bytes(),
        pos: 0,
    };
    let mut es = EDITSTREAM {
        dwCookie: &mut state as *mut _ as usize,
        dwError: 0,
        pfnCallback: Some(rtf_stream_in_cb),
    };
    unsafe {
        let _ = SendMessageW(
            hwnd_rich,
            EM_STREAMIN,
            Some(WPARAM(SF_RTF as usize)),
            Some(LPARAM(&mut es as *mut _ as isize)),
        );
    }
}

pub struct QuickLookWindow {
    hwnd: HWND,
    inner: Rc<RefCell<QuickLookInner>>,
    /// The control that the Tab key gave the focus to last.
    tabbed_to: Cell<Option<HWND>>,
}

impl QuickLookWindow {
    pub fn create(owner: HWND, palette: Palette, probes: Arc<PathProbes>) -> Result<Self, String> {
        let window = Self::create_hidden(owner, palette)?;
        window.inner.borrow_mut().probes = probes;
        unsafe {
            let _ = ShowWindow(window.hwnd, SW_SHOWNORMAL);
            let _ = SetFocus(Some(window.hwnd));
        }
        Ok(window)
    }

    fn create_hidden(owner: HWND, palette: Palette) -> Result<Self, String> {
        register_quicklook_class();
        register_video_host_class();
        let dpi = unsafe { GetDpiForWindow(owner) }.max(96);
        let scale = |dip: i32| -> i32 { (dip * dpi as i32) / 96 };
        let win_w = scale(860);
        let win_h = scale(640);

        let placed = saved_quicklook_bounds(owner, win_w, win_h);
        let x = placed.left;
        let y = placed.top;
        let cw = placed.right - placed.left;
        let ch = placed.bottom - placed.top;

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

        let hwnd_rich = if ensure_msftedit_loaded() {
            unsafe {
                CreateWindowExW(
                    Default::default(),
                    MSFTEDIT_CLASS,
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
                    Some(HMENU(ID_QL_RICH as *mut _)),
                    Some(hinst),
                    None,
                )
            }
            .ok()
        } else {
            None
        };
        if let Some(hrich) = hwnd_rich {
            apply_control_theme(hrich, palette.kind == ThemeKind::Dark);
            unsafe {
                let _ = SendMessageW(
                    hrich,
                    EM_SETBKGNDCOLOR,
                    Some(WPARAM(0)),
                    Some(LPARAM(palette.input_bg.0 as isize)),
                );
            }
        }

        let vhost_cls = wide_z(QUICKLOOK_VIDEO_CLASS);
        let hwnd_video_host = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(vhost_cls.as_ptr()),
                PCWSTR::null(),
                WS_CHILD | WS_CLIPSIBLINGS,
                0,
                0,
                100,
                100,
                Some(hwnd),
                Some(HMENU(ID_QL_VIDEO_HOST as *mut _)),
                Some(hinst),
                None,
            )
            .map_err(|e| format!("Failed to create Quick Look video host: {e}"))?
        };

        let btn_cls = wide_z("BUTTON");
        let make_btn = |id: u16, label: &str, def: bool, visible: bool| -> Result<HWND, String> {
            let txt = wide_z(label);
            let mut style = WS_CHILD
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(if def {
                    BS_DEFPUSHBUTTON as u32
                } else {
                    BS_PUSHBUTTON as u32
                });
            if visible {
                style |= WS_VISIBLE;
            }
            let b = unsafe {
                CreateWindowExW(
                    Default::default(),
                    PCWSTR(btn_cls.as_ptr()),
                    PCWSTR(txt.as_ptr()),
                    style,
                    0,
                    0,
                    100,
                    28,
                    Some(hwnd),
                    Some(HMENU(id as usize as *mut _)),
                    Some(hinst),
                    None,
                )
                .map_err(|e| format!("Failed to create Quick Look button: {e}"))?
            };
            apply_control_theme(b, palette.kind == ThemeKind::Dark);
            Ok(b)
        };

        // Tab follows the order in which the controls are created.
        let btn_video_play = make_btn(ID_QL_VIDEO_PLAY, "Pause", false, false)?;

        let hwnd_video_scrub = unsafe {
            CreateWindowExW(
                Default::default(),
                TRACKBAR_CLASSW,
                PCWSTR::null(),
                WS_CHILD
                    | WS_TABSTOP
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(TBS_HORZ | TBS_NOTICKS),
                0,
                0,
                100,
                24,
                Some(hwnd),
                Some(HMENU(ID_QL_VIDEO_SCRUB as *mut _)),
                Some(hinst),
                None,
            )
            .map_err(|e| format!("Failed to create Quick Look scrub bar: {e}"))?
        };
        apply_control_theme(hwnd_video_scrub, palette.kind == ThemeKind::Dark);
        let btn_video_mute = make_btn(ID_QL_VIDEO_MUTE, "Mute", false, false)?;
        let btn_toggle_view = make_btn(ID_QL_TOGGLE_VIEW, "Raw (R)", false, false)?;
        let btn_pdf_prev = make_btn(ID_QL_PDF_PREV, "◀ Prev", false, false)?;
        let btn_pdf_next = make_btn(ID_QL_PDF_NEXT, "Next ▶", false, false)?;
        let btn_open = make_btn(ID_QL_OPEN, "Open", true, true)?;
        let btn_close = make_btn(ID_QL_CLOSE, "Close", false, true)?;

        let inner = unsafe {
            Rc::new(RefCell::new(QuickLookInner {
                hwnd,
                owner,
                palette,
                style_rev: 0,
                dpi,
                font_ui: HFONT::default(),
                font_title: HFONT::default(),
                font_mono: HFONT::default(),
                brush_page: CreateSolidBrush(palette.page),
                brush_bar: CreateSolidBrush(palette.bar),
                brush_input: CreateSolidBrush(palette.input_bg),
                brush_divider: CreateSolidBrush(palette.divider),
                hwnd_text,
                hwnd_rich,
                hwnd_video_host,
                btn_toggle_view,
                btn_pdf_prev,
                btn_pdf_next,
                btn_video_play,
                hwnd_video_scrub,
                btn_video_mute,
                btn_open,
                btn_close,
                gen_counter: Arc::new(AtomicU64::new(0)),
                pending_payload: Arc::new(Mutex::new(None)),
                worker: QuickLookWorker::start(),
                current_hbmp: None,
                preview_original_size: None,
                preview_is_shell_thumb: false,
                zoom_actual_size: false,
                current_text_active: false,
                text_raw: String::new(),
                text_rtf: String::new(),
                text_format: TextFormatKind::Plain,
                text_rendered_mode: false,
                probes: Arc::default(),
                pdf_meta: Arc::default(),
                pdf_path: None,
                pdf_page_index: 0,
                pdf_page_count: 0,
                pdf_session: None,
                video_player: None,
                video_active: false,
                video_duration_100ns: 0,
                video_pos_100ns: 0,
                video_scrubbing: false,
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
        }

        Ok(Self {
            hwnd,
            inner,
            tabbed_to: Cell::new(None),
        })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn update_theme(&self, palette: Palette) {
        let mut st = self.inner.borrow_mut();
        st.palette = palette;
        st.style_rev += 1;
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
        let dark = palette.kind == ThemeKind::Dark;
        apply_immersive_dark_titlebar(self.hwnd, &palette);
        for ctrl in [
            st.hwnd_text,
            st.btn_open,
            st.btn_close,
            st.btn_toggle_view,
            st.btn_pdf_prev,
            st.btn_pdf_next,
            st.btn_video_play,
            st.hwnd_video_scrub,
            st.btn_video_mute,
        ] {
            apply_control_theme(ctrl, dark);
        }
        if let Some(hrich) = st.hwnd_rich {
            apply_control_theme(hrich, dark);
        }
        // The background colour changes together with the new RTF, in `sync_text_view`,
        // so the old text colours are never shown on the new background.
        if st.current_text_active && st.text_format != TextFormatKind::Plain {
            st.request_restyle();
        }
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    /// What is shown now: nothing yet, or the text, the headline and the detail.
    #[cfg(test)]
    pub fn shown_text(&self) -> Option<String> {
        let st = self.inner.borrow();
        (!st.loading).then(|| format!("{}{} {}", st.text_raw, st.headline, st.subline))
    }

    /// Shows that `name` is on its way. What was shown before is gone, and so are its late results.
    pub fn show_loading(&self, name: &str) {
        self.begin_item(name, String::new(), "Open", None);
    }

    /// Shows a message in place of a preview of `name`.
    pub fn show_message(&self, name: &str, headline: &str, detail: &str) {
        self.begin_item(name, String::new(), "Open", None);
        let mut st = self.inner.borrow_mut();
        st.loading = false;
        st.headline = headline.to_string();
        st.subline = detail.to_string();
    }

    /// Clears the window for another item and returns the generation that its results need.
    fn begin_item(
        &self,
        name: &str,
        footer: String,
        open_label: &str,
        pdf_path: Option<WidePath>,
    ) -> u64 {
        let title_w = wide_z(&format!("{name} — Quick Look"));
        let open_w = wide_z(open_label);
        let (btn_open, generation) = {
            let mut st = self.inner.borrow_mut();
            let next_gen = st.gen_counter.fetch_add(1, Ordering::AcqRel) + 1;
            st.loading = true;
            st.clear_bitmap();
            st.stop_pdf();
            st.stop_video();
            st.hide_all_mode_controls(false);
            st.zoom_actual_size = false;
            st.preview_original_size = None;
            st.preview_is_shell_thumb = false;
            st.current_text_active = false;
            st.text_raw.clear();
            st.text_rtf.clear();
            st.text_format = TextFormatKind::Plain;
            st.text_rendered_mode = false;
            st.pdf_path = pdf_path;
            st.pdf_page_index = 0;
            st.pdf_page_count = 0;
            st.headline.clear();
            st.subline.clear();
            st.footer_text = footer;
            (st.btn_open, next_gen)
        };
        unsafe {
            let _ = SetWindowTextW(self.hwnd, PCWSTR(title_w.as_ptr()));
            let _ = SetWindowTextW(btn_open, PCWSTR(open_w.as_ptr()));
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
        generation
    }

    pub fn show_item(&self, path: &WidePath, is_dir: bool, open_label: &str) {
        let kind = classify_quicklook_kind(path, is_dir);
        let generation = self.begin_item(
            &path.display_name(),
            strip_extended_prefix_string(path),
            open_label,
            (kind == QuickLookKind::Pdf).then(|| path.clone()),
        );
        let (gen_arc, pending_arc) = {
            let st = self.inner.borrow();
            (Arc::clone(&st.gen_counter), Arc::clone(&st.pending_payload))
        };
        let hwnd_raw = self.hwnd.0 as isize;

        if kind == QuickLookKind::Pdf {
            let (probes, slot) = {
                let st = self.inner.borrow();
                (Arc::clone(&st.probes), Arc::clone(&st.pdf_meta))
            };
            let pdf = path.clone();
            let step = ProbeStep::new(path, move |cancel| {
                let meta = query_file_meta(&pdf);
                if cancel.load(Ordering::Acquire) || gen_arc.load(Ordering::Acquire) != generation {
                    return None;
                }
                if let Ok(mut slot) = slot.lock()
                    && slot.as_ref().is_none_or(|(newest, _)| *newest < generation)
                {
                    *slot = Some((generation, meta));
                }
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut _)),
                        WM_APP_QUICKLOOK_PDF_META,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
                None
            });
            probes.request(ProbeKey::QuickLook, step);
            return;
        }

        let st = self.inner.borrow();
        st.worker.submit(QuickLookRequest {
            gen_counter: gen_arc,
            pending_payload: pending_arc,
            hwnd_raw,
            generation,
            palette: st.palette,
            style_rev: st.style_rev,
            job: QuickLookJob::Load {
                path: path.clone(),
                is_dir,
            },
        });
    }

    pub fn handle_keydown(&self, msg_hwnd: HWND, vk: u16) -> bool {
        let is_down = |key: VIRTUAL_KEY| unsafe { GetKeyState(key.0 as i32) } < 0;
        if vk == VK_TAB.0 && !is_down(VK_CONTROL) {
            let to = focus_next_control(self.hwnd, msg_hwnd, is_down(VK_SHIFT));
            self.tabbed_to.set(to);
            return true;
        }
        // Enter, Space and the arrow keys belong to a control only if the user went there with
        // Tab. After a mouse click they still open, close and step.
        if self.tabbed_to.get() == Some(msg_hwnd) {
            let id = unsafe { GetDlgCtrlID(msg_hwnd) } as u16;
            if id == ID_QL_VIDEO_SCRUB as u16 {
                let moves = [VK_LEFT, VK_RIGHT, VK_UP, VK_DOWN, VK_PRIOR, VK_NEXT];
                if moves.iter().any(|key| key.0 == vk) {
                    return false;
                }
            } else if ![ID_QL_TEXT as u16, ID_QL_RICH as u16].contains(&id)
                && (vk == VK_RETURN.0 || vk == VK_SPACE.0)
            {
                let clicked = WPARAM(id as usize | (BN_CLICKED as usize) << 16);
                let button = LPARAM(msg_hwnd.0 as isize);
                unsafe { SendMessageW(self.hwnd, WM_COMMAND, Some(clicked), Some(button)) };
                return true;
            }
        }
        let (
            owner,
            hwnd_text,
            hwnd_rich,
            text_active,
            text_format,
            has_hbmp,
            pdf_page_index,
            pdf_page_count,
            video_active,
        ) = {
            let st = self.inner.borrow();
            (
                st.owner,
                st.hwnd_text,
                st.hwnd_rich,
                st.current_text_active,
                st.text_format,
                st.current_hbmp.is_some(),
                st.pdf_page_index,
                st.pdf_page_count,
                st.video_active,
            )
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
        if vk == b'R' as u16
            && text_active
            && text_format != TextFormatKind::Plain
            && hwnd_rich.is_some()
        {
            let mut st = self.inner.borrow_mut();
            st.text_rendered_mode = !st.text_rendered_mode;
            st.sync_text_view();
            let focus_hwnd = if st.text_rendered_mode {
                st.hwnd_rich.unwrap_or(st.hwnd_text)
            } else {
                st.hwnd_text
            };
            unsafe {
                let _ = SetFocus(Some(focus_hwnd));
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
            return true;
        }
        if vk == b'Z' as u16 && !text_active && !video_active && has_hbmp {
            let mut st = self.inner.borrow_mut();
            if st.current_hbmp.is_some() {
                st.zoom_actual_size = !st.zoom_actual_size;
                unsafe {
                    let _ = InvalidateRect(Some(self.hwnd), None, true);
                }
                return true;
            }
        }
        if pdf_page_count > 1 && (vk == VK_PRIOR.0 || vk == VK_NEXT.0) {
            let target = if vk == VK_PRIOR.0 {
                pdf_page_index.saturating_sub(1)
            } else {
                (pdf_page_index + 1).min(pdf_page_count - 1)
            };
            if target != pdf_page_index {
                request_pdf_page_from_cell(&self.inner, self.hwnd, target);
            }
            return true;
        }
        if video_active && (vk == b'P' as u16 || vk == b'K' as u16) {
            let mut st = self.inner.borrow_mut();
            if let Some(ref player) = st.video_player {
                let playing = player.toggle_play_pause();
                let lbl = wide_z(if playing { "Pause" } else { "Play" });
                unsafe {
                    let _ = SetWindowTextW(st.btn_video_play, PCWSTR(lbl.as_ptr()));
                }
                let _ = &mut st;
                return true;
            }
        }
        if video_active && vk == b'M' as u16 {
            let st = self.inner.borrow();
            if let Some(ref player) = st.video_player {
                let muted = player.toggle_mute();
                let lbl = wide_z(if muted { "Unmute" } else { "Mute" });
                unsafe {
                    let _ = SetWindowTextW(st.btn_video_mute, PCWSTR(lbl.as_ptr()));
                }
                return true;
            }
        }
        let in_text_ctrl = msg_hwnd == hwnd_text || hwnd_rich.is_some_and(|h| h == msg_hwnd);
        if vk == VK_LEFT.0 || (vk == VK_UP.0 && !(text_active && in_text_ctrl)) {
            unsafe {
                let _ = PostMessageW(Some(owner), WM_APP_QUICKLOOK_STEP, WPARAM(0), LPARAM(0));
            }
            return true;
        }
        if vk == VK_RIGHT.0 || (vk == VK_DOWN.0 && !(text_active && in_text_ctrl)) {
            unsafe {
                let _ = PostMessageW(Some(owner), WM_APP_QUICKLOOK_STEP, WPARAM(1), LPARAM(0));
            }
            return true;
        }
        false
    }

    pub fn close(&self) {
        remember_quicklook_bounds(self.hwnd);
        {
            let mut st = self.inner.borrow_mut();
            st.gen_counter.fetch_add(1, Ordering::AcqRel);
            st.probes.cancel(ProbeKey::QuickLook);
            st.worker.shutdown();
            st.stop_pdf();
            st.stop_video();
        }
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

enum QuickLookJob {
    Load {
        path: WidePath,
        is_dir: bool,
    },
    Restyle {
        body: String,
        format: TextFormatKind,
    },
    #[cfg(test)]
    Panic,
}

struct QuickLookRequest {
    gen_counter: Arc<AtomicU64>,
    pending_payload: Arc<Mutex<Option<QuickLookPayload>>>,
    hwnd_raw: isize,
    generation: u64,
    palette: Palette,
    style_rev: u64,
    job: QuickLookJob,
}

#[derive(Default)]
struct QuickLookWorkerSlot {
    pending: Option<QuickLookRequest>,
    stopped: bool,
}

/// Persistent single-thread latest-slot worker for Quick Look previews (BL-010).
/// Rapid stepping overwrites the pending slot instead of spawning unbounded threads.
struct QuickLookWorker {
    state: Arc<(Mutex<QuickLookWorkerSlot>, Condvar)>,
}

impl QuickLookWorker {
    fn start() -> Self {
        let state = Arc::new((Mutex::new(QuickLookWorkerSlot::default()), Condvar::new()));
        let worker_state = Arc::clone(&state);
        let _ = thread::Builder::new()
            .name("lc-quicklook".into())
            .spawn(move || {
                let _com =
                    ComAptGuard(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok());
                loop {
                    let req = {
                        let Ok(mut guard) = worker_state.0.lock() else {
                            return;
                        };
                        while guard.pending.is_none() && !guard.stopped {
                            match worker_state.1.wait(guard) {
                                Ok(g) => guard = g,
                                Err(_) => return,
                            }
                        }
                        if guard.stopped {
                            return;
                        }
                        guard.pending.take()
                    };
                    let Some(req) = req else {
                        continue;
                    };
                    if req.gen_counter.load(Ordering::Acquire) != req.generation {
                        continue;
                    }
                    let payload = run_quicklook_job(&req);
                    if publish_latest_payload(&req.pending_payload, &req.gen_counter, payload)
                        && req.hwnd_raw != 0
                    {
                        unsafe {
                            let _ = PostMessageW(
                                Some(HWND(req.hwnd_raw as *mut _)),
                                WM_APP_QUICKLOOK_READY,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                }
            });
        Self { state }
    }

    fn submit(&self, req: QuickLookRequest) {
        if let Ok(mut guard) = self.state.0.lock() {
            if guard.stopped {
                return;
            }
            guard.pending = Some(req);
            self.state.1.notify_one();
        }
    }

    fn shutdown(&self) {
        if let Ok(mut guard) = self.state.0.lock() {
            guard.pending = None;
            guard.stopped = true;
            self.state.1.notify_all();
        }
    }
}

impl Drop for QuickLookWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Build the payload for `req`. A panic on one item becomes an error preview, so the
/// worker survives to preview the next item.
fn run_quicklook_job(req: &QuickLookRequest) -> QuickLookPayload {
    catch_unwind(AssertUnwindSafe(|| match &req.job {
        QuickLookJob::Load { path, is_dir } => {
            let mut payload = build_quicklook_payload(req.generation, path, *is_dir);
            if let PreviewContent::Text {
                body,
                format,
                rtf,
                style_rev,
            } = &mut payload.content
            {
                *rtf = build_text_rtf(*format, body, &req.palette);
                *style_rev = req.style_rev;
            }
            payload
        }
        QuickLookJob::Restyle { body, format } => QuickLookPayload {
            generation: req.generation,
            footer: String::new(),
            content: PreviewContent::RestyledText {
                rtf: build_text_rtf(*format, body, &req.palette),
            },
        },
        #[cfg(test)]
        QuickLookJob::Panic => panic!("test panic in the Quick Look worker"),
    }))
    .unwrap_or_else(|_| QuickLookPayload {
        generation: req.generation,
        footer: "Preview failed".to_string(),
        content: PreviewContent::Info {
            headline: "Unable to preview this file".to_string(),
            subline: "An unexpected error occurred while building the preview.".to_string(),
        },
    })
}

fn build_text_rtf(format: TextFormatKind, body: &str, palette: &Palette) -> String {
    if format == TextFormatKind::Plain {
        return String::new();
    }
    let base_pt = (10 * read_text_scale_factor() as i32 + 50) / 100;
    render_text_to_rtf(format, body, palette, base_pt)
}

/// Publish `payload` only if it still matches `gen_counter` and is not older than
/// any already-buffered payload waiting for the UI thread.
fn publish_latest_payload(
    pending: &Mutex<Option<QuickLookPayload>>,
    gen_counter: &AtomicU64,
    payload: QuickLookPayload,
) -> bool {
    if gen_counter.load(Ordering::Acquire) != payload.generation {
        return false;
    }
    let Ok(mut slot) = pending.lock() else {
        return false;
    };
    if gen_counter.load(Ordering::Acquire) != payload.generation {
        return false;
    }
    if slot
        .as_ref()
        .is_some_and(|existing| existing.generation > payload.generation)
    {
        return false;
    }
    *slot = Some(payload);
    true
}

pub fn format_zoom_footer(
    base_footer: &str,
    preview_w: u32,
    preview_h: u32,
    original_size: Option<(u32, u32)>,
    is_shell_thumb: bool,
) -> String {
    if is_shell_thumb {
        format!("{base_footer}   |   Thumbnail {preview_w}×{preview_h} (Z to fit)")
    } else if let Some((ow, oh)) = original_size
        && (ow > preview_w || oh > preview_h)
    {
        format!("{base_footer}   |   Preview 1:1 ({preview_w}×{preview_h} of {ow}×{oh}, Z to fit)")
    } else {
        format!("{base_footer}   |   1:1 (Z to fit)")
    }
}

/// Starts to render the PDF that `show_item` was called for, now that its size and date are known.
fn start_pdf_session(cell: &RefCell<QuickLookInner>, hwnd: HWND) {
    let (path, generation, meta_info, gen_arc, pending_arc, render_edge) = {
        let st = cell.borrow();
        let answer = st.pdf_meta.lock().ok().and_then(|mut slot| slot.take());
        let (Some((generation, meta)), Some(path)) = (answer, st.pdf_path.clone()) else {
            return;
        };
        if st.gen_counter.load(Ordering::Acquire) != generation {
            return;
        }
        (
            path,
            generation,
            meta,
            Arc::clone(&st.gen_counter),
            Arc::clone(&st.pending_payload),
            st.pdf_render_edge(),
        )
    };
    let hwnd_raw = hwnd.0 as isize;
    let cloud = meta_info
        .as_ref()
        .is_some_and(|m| is_cloud_or_offline_attrs(m.attrs));
    let size_bytes = meta_info.as_ref().map_or(0, |m| m.size);
    let date_str = meta_info
        .as_ref()
        .map(|m| format_filetime_display(m.modified_ft))
        .unwrap_or_default();

    if cloud {
        let payload = QuickLookPayload {
            generation,
            footer: format!("PDF   |   {}", format_human_bytes(size_bytes)),
            content: PreviewContent::Info {
                headline: path.display_name(),
                subline: "Online-only cloud PDF — open to download and view.".to_string(),
            },
        };
        if publish_latest_payload(&pending_arc, &gen_arc, payload) {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd_raw as *mut _)),
                    WM_APP_QUICKLOOK_READY,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
        return;
    }

    let doc_name = path.display_name();
    let pending_cb = Arc::clone(&pending_arc);
    let gen_cb = Arc::clone(&gen_arc);
    let session = PdfSession::start(
        path.clone(),
        generation,
        render_edge,
        Arc::clone(&gen_arc),
        move |outcome: PdfRenderResult| {
            let payload = match outcome.result {
                Ok(page) => {
                    let mut parts = vec![
                        format!("Page {} / {}", page.page_index + 1, page.page_count),
                        format_human_bytes(size_bytes),
                    ];
                    if !date_str.is_empty() {
                        parts.push(date_str.clone());
                    }
                    QuickLookPayload {
                        generation: outcome.generation,
                        footer: parts.join("   |   "),
                        content: PreviewContent::PdfPage {
                            page_index: page.page_index,
                            page_count: page.page_count,
                            width: page.width,
                            height: page.height,
                            bgra: page.bgra,
                        },
                    }
                }
                Err(msg) => QuickLookPayload {
                    generation: outcome.generation,
                    footer: format!("PDF   |   {}", format_human_bytes(size_bytes)),
                    content: PreviewContent::Info {
                        headline: doc_name.clone(),
                        subline: msg,
                    },
                },
            };
            if publish_latest_payload(&pending_cb, &gen_cb, payload) {
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut _)),
                        WM_APP_QUICKLOOK_READY,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        },
    );
    let mut st = cell.borrow_mut();
    if st.gen_counter.load(Ordering::Acquire) == generation {
        st.pdf_session = Some(session);
    } else {
        session.shutdown();
    }
}

fn request_pdf_page_from_cell(cell: &RefCell<QuickLookInner>, hwnd: HWND, page_index: u32) {
    let footer_rc = {
        let mut st = cell.borrow_mut();
        if st.pdf_session.is_none() || st.pdf_page_count == 0 {
            return;
        }
        let target = page_index.min(st.pdf_page_count - 1);
        let next_gen = st.gen_counter.fetch_add(1, Ordering::AcqRel) + 1;
        st.pdf_page_index = target;
        let edge = st.pdf_render_edge();
        st.footer_text = format!("Page {} / {}   |   Loading…", target + 1, st.pdf_page_count);
        unsafe {
            let _ = EnableWindow(st.btn_pdf_prev, target > 0);
            let _ = EnableWindow(st.btn_pdf_next, target + 1 < st.pdf_page_count);
        }
        if let Some(ref session) = st.pdf_session {
            session.request_page(next_gen, target, edge);
        }
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut rc);
        }
        let fh = st.footer_height();
        RECT {
            left: 0,
            top: (rc.bottom - fh).max(0),
            right: rc.right,
            bottom: rc.bottom,
        }
    };
    unsafe {
        let _ = InvalidateRect(Some(hwnd), Some(&footer_rc), false);
    }
}

fn build_quicklook_payload(generation: u64, path: &WidePath, is_dir: bool) -> QuickLookPayload {
    let kind = classify_quicklook_kind(path, is_dir);
    let clean = strip_extended_prefix_string(path);
    let ext = file_ext_lower(path);
    let ext_clean = ext.trim_start_matches('.');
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
                        original_size: Some((orig_w, orig_h)),
                        is_shell_thumbnail: false,
                        bgra: bmp.bgra,
                    },
                };
            }
            if let Ok(Some(bmp)) = decode_shell_thumbnail(path, 512, cloud) {
                let mut parts = vec![
                    format!("Thumbnail {} × {}", bmp.width, bmp.height),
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
                        original_size: None,
                        is_shell_thumbnail: true,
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
                if let Some((mut body, lines, encoding)) =
                    decode_text_preview_with_cap(slice, truncated)
                {
                    if truncated {
                        body.push_str("\r\n\r\n… (preview truncated at 256 KB)");
                    }
                    let format = classify_text_format(ext_clean);
                    let format_tag = match format {
                        TextFormatKind::Markdown => "Markdown",
                        TextFormatKind::Json => "JSON",
                        TextFormatKind::Xml => "XML",
                        TextFormatKind::Html => "HTML",
                        TextFormatKind::Plain => "",
                    };
                    let footer = if format_tag.is_empty() {
                        format!(
                            "{encoding}   |   {} lines   |   {}{}",
                            format_thousands(lines as u64),
                            format_human_bytes(size_bytes),
                            if truncated { " (truncated)" } else { "" }
                        )
                    } else {
                        format!(
                            "{format_tag}   |   {encoding}   |   {} lines   |   {}{}",
                            format_thousands(lines as u64),
                            format_human_bytes(size_bytes),
                            if truncated { " (truncated)" } else { "" }
                        )
                    };
                    return QuickLookPayload {
                        generation,
                        footer,
                        content: PreviewContent::Text {
                            body,
                            format,
                            rtf: String::new(),
                            style_rev: 0,
                        },
                    };
                }
            }
            fallback_other_payload(generation, path, &ext, meta_info.as_ref())
        }
        QuickLookKind::Pdf => fallback_other_payload(generation, path, &ext, meta_info.as_ref()),
        QuickLookKind::Video => {
            let cloud = meta_info
                .as_ref()
                .is_some_and(|m| is_cloud_or_offline_attrs(m.attrs));
            let size_bytes = meta_info.as_ref().map_or(0, |m| m.size);
            let date_str = meta_info
                .as_ref()
                .map(|m| format_filetime_display(m.modified_ft))
                .unwrap_or_default();
            let type_label = if ext_clean.is_empty() {
                "Video".to_string()
            } else {
                format!("{} Video", ext_clean.to_ascii_uppercase())
            };
            let mut parts = vec![type_label, format_human_bytes(size_bytes)];
            if !date_str.is_empty() {
                parts.push(date_str);
            }
            let footer = parts.join("   |   ");
            if cloud {
                return QuickLookPayload {
                    generation,
                    footer,
                    content: PreviewContent::Info {
                        headline: path.display_name(),
                        subline: "Online-only cloud video — open to download and play.".to_string(),
                    },
                };
            }
            QuickLookPayload {
                generation,
                footer,
                content: PreviewContent::Video { path: path.clone() },
            }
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
                original_size: None,
                is_shell_thumbnail: true,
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

type PdfMetaSlot = Arc<Mutex<Option<(u64, Option<FileMetaInfo>)>>>;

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

fn register_video_host_class() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let hinst: HINSTANCE =
            unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
        let cls = wide_z(QUICKLOOK_VIDEO_CLASS);
        let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
        let black = unsafe { GetStockObject(BLACK_BRUSH) };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(video_host_wndproc),
            hInstance: hinst,
            hCursor: cursor,
            hbrBackground: HBRUSH(black.0),
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassExW(&wc);
        }
    });
}

unsafe extern "system" fn video_host_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_LBUTTONDOWN => {
            if let Ok(parent) = unsafe { windows::Win32::UI::WindowsAndMessaging::GetParent(hwnd) }
            {
                let wp = ((BN_CLICKED as usize) << 16) | (ID_QL_VIDEO_PLAY as usize);
                unsafe {
                    let _ = PostMessageW(Some(parent), WM_COMMAND, WPARAM(wp), LPARAM(0));
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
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
            style: CS_DBLCLKS,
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
    let res = catch_unwind(AssertUnwindSafe(|| unsafe {
        quicklook_wndproc_inner(hwnd, msg, wparam, lparam)
    }));
    res.unwrap_or(LRESULT(0))
}

unsafe fn quicklook_wndproc_inner(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<QuickLookInner>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &*ptr };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            if let Ok(st) = state.try_borrow() {
                st.layout_controls();
                if let Some(ref player) = st.video_player {
                    player.update_video();
                }
            }
            remember_quicklook_bounds(hwnd);
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOVE => {
            remember_quicklook_bounds(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            if let Ok(mut st) = state.try_borrow_mut()
                && st.current_hbmp.is_some()
                && !st.current_text_active
                && !st.video_active
            {
                st.zoom_actual_size = !st.zoom_actual_size;
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, true);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as u16) as i16 as i32;
            let action = {
                let st = state.borrow();
                if st.pdf_page_count > 1 && !st.current_text_active && !st.video_active {
                    if delta < 0 && st.pdf_page_index + 1 < st.pdf_page_count {
                        Some(st.pdf_page_index + 1)
                    } else if delta > 0 && st.pdf_page_index > 0 {
                        Some(st.pdf_page_index - 1)
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some(target_page) = action {
                request_pdf_page_from_cell(state, hwnd, target_page);
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            if let Ok(mut st) = state.try_borrow_mut() {
                st.dpi = new_dpi.max(96);
                st.rebuild_fonts();
                st.layout_controls();
                if st.current_text_active && st.text_format != TextFormatKind::Plain {
                    st.sync_text_view();
                }
                if let Some(ref player) = st.video_player {
                    player.update_video();
                }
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
        WM_APP_QUICKLOOK_PDF_META => {
            start_pdf_session(state, hwnd);
            LRESULT(0)
        }
        WM_APP_QUICKLOOK_READY => {
            let payload = state
                .try_borrow()
                .ok()
                .and_then(|st| st.pending_payload.lock().ok().and_then(|mut g| g.take()));
            if let Some(p) = payload {
                let applied = state.borrow_mut().apply_payload(p);
                if applied {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, true);
                    }
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == IDT_QL_VIDEO_TIMER {
                let invalidate_time = {
                    let mut st = state.borrow_mut();
                    let polled = if st.video_active {
                        st.video_player.as_ref().map(|player| {
                            (
                                player.duration_100ns(),
                                if st.video_scrubbing {
                                    None
                                } else {
                                    player.position_100ns()
                                },
                                player.state(),
                            )
                        })
                    } else {
                        None
                    };
                    if let Some((dur_opt, pos_opt, state_opt)) = polled {
                        if let Some(d) = dur_opt {
                            st.video_duration_100ns = d;
                        }
                        if let Some(p) = pos_opt {
                            st.video_pos_100ns = p;
                            if st.video_duration_100ns > 0 {
                                let ratio = ((p.max(0) as i128 * 1000)
                                    / st.video_duration_100ns.max(1) as i128)
                                    .clamp(0, 1000)
                                    as isize;
                                unsafe {
                                    let _ = SendMessageW(
                                        st.hwnd_video_scrub,
                                        TBM_SETPOS,
                                        Some(WPARAM(1)),
                                        Some(LPARAM(ratio)),
                                    );
                                }
                            }
                        }
                        if let Some(pstate) = state_opt {
                            let label = if pstate == MFP_MEDIAPLAYER_STATE_PLAYING {
                                "Pause"
                            } else {
                                "Play"
                            };
                            let lbl_w = wide_z(label);
                            unsafe {
                                let _ = SetWindowTextW(st.btn_video_play, PCWSTR(lbl_w.as_ptr()));
                            }
                        }
                        let mut crc = RECT::default();
                        unsafe {
                            let _ = GetClientRect(hwnd, &mut crc);
                        }
                        Some(st.video_time_rect(&crc))
                    } else {
                        None
                    }
                };
                if let Some(trc) = invalidate_time {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), Some(&trc), false);
                    }
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_HSCROLL => {
            let ctrl = HWND(lparam.0 as *mut _);
            let scrub_hwnd = state.borrow().hwnd_video_scrub;
            if ctrl == scrub_hwnd {
                let code = (wparam.0 & 0xFFFF) as u32;
                let pos = unsafe {
                    SendMessageW(scrub_hwnd, TBM_GETPOS_MSG, None, None)
                        .0
                        .clamp(0, 1000)
                } as i128;
                let time_rect = {
                    let mut st = state.borrow_mut();
                    let dur = st.video_duration_100ns.max(0) as i128;
                    let target_100ns = ((dur * pos) / 1000) as i64;
                    if code == TB_THUMBTRACK {
                        st.video_scrubbing = true;
                        st.video_pos_100ns = target_100ns;
                        if let Some(ref player) = st.video_player {
                            player.seek_100ns(target_100ns);
                        }
                    } else if code == TB_THUMBPOSITION
                        || code == TB_ENDTRACK
                        || code == SB_ENDSCROLL.0 as u32
                    {
                        st.video_scrubbing = false;
                        st.video_pos_100ns = target_100ns;
                        if let Some(ref player) = st.video_player {
                            player.seek_100ns(target_100ns);
                        }
                    }
                    let mut crc = RECT::default();
                    unsafe {
                        let _ = GetClientRect(hwnd, &mut crc);
                    }
                    st.video_time_rect(&crc)
                };
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), Some(&time_rect), false);
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
            let Ok(st) = state.try_borrow() else {
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            };
            let hdc = HDC(wparam.0 as *mut _);
            let ctrl = HWND(lparam.0 as *mut _);
            if ctrl == st.hwnd_text || st.hwnd_rich.is_some_and(|h| h == ctrl) {
                unsafe {
                    SetTextColor(hdc, st.palette.text);
                    SetBkColor(hdc, st.palette.input_bg);
                }
                LRESULT(st.brush_input.0 as isize)
            } else if ctrl == st.hwnd_video_scrub {
                unsafe {
                    SetTextColor(hdc, st.palette.text);
                    SetBkColor(hdc, st.palette.bar);
                }
                LRESULT(st.brush_bar.0 as isize)
            } else {
                unsafe {
                    SetTextColor(hdc, st.palette.text);
                    SetBkColor(hdc, st.palette.page);
                }
                LRESULT(st.brush_page.0 as isize)
            }
        }
        WM_CTLCOLORBTN => {
            let Ok(st) = state.try_borrow() else {
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            };
            unsafe {
                SetBkColor(HDC(wparam.0 as *mut _), st.palette.bar);
            }
            LRESULT(st.brush_bar.0 as isize)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as u16;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u16;
            if code == BN_CLICKED as u16 {
                if id == ID_QL_OPEN {
                    let owner = state.borrow().owner;
                    unsafe {
                        let _ =
                            PostMessageW(Some(owner), WM_APP_QUICKLOOK_OPEN, WPARAM(0), LPARAM(0));
                    }
                    return LRESULT(0);
                } else if id == ID_QL_CLOSE {
                    let owner = state.borrow().owner;
                    unsafe {
                        let _ =
                            PostMessageW(Some(owner), WM_APP_QUICKLOOK_CLOSE, WPARAM(0), LPARAM(0));
                    }
                    return LRESULT(0);
                } else if id == ID_QL_TOGGLE_VIEW {
                    {
                        let mut st = state.borrow_mut();
                        if st.current_text_active && st.text_format != TextFormatKind::Plain {
                            st.text_rendered_mode = !st.text_rendered_mode;
                            st.sync_text_view();
                        }
                    }
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    return LRESULT(0);
                } else if id == ID_QL_PDF_PREV || id == ID_QL_PDF_NEXT {
                    let target = {
                        let st = state.borrow();
                        if st.pdf_page_count > 1 {
                            if id == ID_QL_PDF_PREV {
                                Some(st.pdf_page_index.saturating_sub(1))
                            } else {
                                Some((st.pdf_page_index + 1).min(st.pdf_page_count - 1))
                            }
                        } else {
                            None
                        }
                    };
                    if let Some(p) = target {
                        request_pdf_page_from_cell(state, hwnd, p);
                    }
                    return LRESULT(0);
                } else if id == ID_QL_VIDEO_PLAY {
                    let st = state.borrow();
                    if let Some(ref player) = st.video_player {
                        let playing = player.toggle_play_pause();
                        let lbl = wide_z(if playing { "Pause" } else { "Play" });
                        unsafe {
                            let _ = SetWindowTextW(st.btn_video_play, PCWSTR(lbl.as_ptr()));
                        }
                    }
                    return LRESULT(0);
                } else if id == ID_QL_VIDEO_MUTE {
                    let st = state.borrow();
                    if let Some(ref player) = st.video_player {
                        let muted = player.toggle_mute();
                        let lbl = wide_z(if muted { "Unmute" } else { "Mute" });
                        unsafe {
                            let _ = SetWindowTextW(st.btn_video_mute, PCWSTR(lbl.as_ptr()));
                        }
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
            let Ok(st) = state.try_borrow() else {
                unsafe {
                    let _ = windows::Win32::Graphics::Gdi::EndPaint(hwnd, &ps);
                }
                return LRESULT(0);
            };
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
                if !st.video_active {
                    FillRect(hdc, &canvas, st.brush_page);
                } else {
                    let vbh = st.video_bar_height();
                    let vbar_top = (canvas.bottom - vbh).max(0);
                    let vdiv_rc = RECT {
                        left: 0,
                        top: vbar_top,
                        right: rc.right,
                        bottom: (vbar_top + 1).min(canvas.bottom),
                    };
                    let vbar_rc = RECT {
                        left: 0,
                        top: vdiv_rc.bottom,
                        right: rc.right,
                        bottom: canvas.bottom,
                    };
                    FillRect(hdc, &vdiv_rc, st.brush_divider);
                    FillRect(hdc, &vbar_rc, st.brush_bar);
                }
                FillRect(hdc, &div_rc, st.brush_divider);
                FillRect(hdc, &footer_rc, st.brush_bar);
                SetBkMode(hdc, TRANSPARENT);
            }

            if st.video_active {
                let mut time_rc = st.video_time_rect(&rc);
                let cur_secs = (st.video_pos_100ns.max(0) / 10_000_000) as u64;
                let tot_secs = (st.video_duration_100ns.max(0) / 10_000_000) as u64;
                let txt = format!(
                    "{} / {}",
                    format_duration_mmss(cur_secs),
                    format_duration_mmss(tot_secs)
                );
                let mut tw: Vec<u16> = txt.encode_utf16().collect();
                unsafe {
                    SelectObject(hdc, HGDIOBJ(st.font_ui.0));
                    SetTextColor(hdc, st.palette.secondary);
                    DrawTextW(
                        hdc,
                        &mut tw,
                        &mut time_rc,
                        DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                }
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
                let dst = if st.zoom_actual_size {
                    let dw = iw as i32;
                    let dh = ih as i32;
                    let x = canvas.left + ((canvas.right - canvas.left - dw) / 2);
                    let y = canvas.top + ((canvas.bottom - canvas.top - dh) / 2);
                    RECT {
                        left: x,
                        top: y,
                        right: x + dw,
                        bottom: y + dh,
                    }
                } else {
                    fit_preview_rect(canvas, iw, ih, st.scale(16))
                };
                unsafe {
                    let mem = CreateCompatibleDC(Some(hdc));
                    if !mem.is_invalid() {
                        let old = SelectObject(mem, HGDIOBJ(hb.0));
                        if st.zoom_actual_size {
                            let clip_l = dst.left.max(canvas.left);
                            let clip_t = dst.top.max(canvas.top);
                            let clip_r = dst.right.min(canvas.right);
                            let clip_b = dst.bottom.min(canvas.bottom);
                            if clip_r > clip_l && clip_b > clip_t {
                                let _ = BitBlt(
                                    hdc,
                                    clip_l,
                                    clip_t,
                                    clip_r - clip_l,
                                    clip_b - clip_t,
                                    Some(mem),
                                    clip_l - dst.left,
                                    clip_t - dst.top,
                                    SRCCOPY,
                                );
                            }
                        } else {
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
                        }
                        let _ = SelectObject(mem, old);
                        let _ = DeleteDC(mem);
                    }
                    if !st.zoom_actual_size {
                        let frame = RECT {
                            left: dst.left - 1,
                            top: dst.top - 1,
                            right: dst.right + 1,
                            bottom: dst.bottom + 1,
                        };
                        FrameRect(hdc, &frame, st.brush_divider);
                    }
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
            let reserve_btns = if st.current_text_active
                && st.text_format != TextFormatKind::Plain
                && st.hwnd_rich.is_some()
            {
                st.scale(132 + 84 + 116 + 38)
            } else if st.pdf_page_count > 1 {
                st.scale(132 + 84 + 76 + 76 + 44)
            } else {
                st.scale(132 + 84 + 28)
            };
            let mut frc = RECT {
                left: footer_rc.left + pad,
                top: footer_rc.top,
                right: (footer_rc.right - reserve_btns).max(footer_rc.left + pad + 20),
                bottom: footer_rc.bottom,
            };
            unsafe {
                SelectObject(hdc, HGDIOBJ(st.font_ui.0));
                SetTextColor(hdc, st.palette.secondary);
                let footer_display = if let Some((_, iw, ih)) = st.current_hbmp
                    && st.zoom_actual_size
                {
                    format_zoom_footer(
                        &st.footer_text,
                        iw,
                        ih,
                        st.preview_original_size,
                        st.preview_is_shell_thumb,
                    )
                } else {
                    st.footer_text.clone()
                };
                let mut fw: Vec<u16> = footer_display.encode_utf16().collect();
                // DrawTextW reads the first character even if there is none.
                if !fw.is_empty() {
                    DrawTextW(
                        hdc,
                        &mut fw,
                        &mut frc,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                    );
                }
                let _ = windows::Win32::Graphics::Gdi::EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            if let Ok(mut st) = state.try_borrow_mut() {
                st.stop_pdf();
                st.stop_video();
            }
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
            QuickLookKind::Video
        );
        assert_eq!(
            classify_quicklook_kind(&WidePath::from_str_lossless(r"C:\a\manual.pdf"), false),
            QuickLookKind::Pdf
        );
        assert_eq!(
            classify_quicklook_kind(&WidePath::from_str_lossless(r"C:\a\archive.bin"), false),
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
        assert!(decode_text_preview(b"bplist00\xD1\x01\x02").is_none());
    }

    #[test]
    fn supported_document_extensions_route_to_text_and_format_renderers() {
        for (name, expected_fmt) in [
            ("index.xhtml", TextFormatKind::Html),
            ("PAGE.XHTML", TextFormatKind::Html),
            ("MainWindow.xaml", TextFormatKind::Xml),
            ("App.csproj", TextFormatKind::Xml),
            ("Native.vcxproj", TextFormatKind::Xml),
            ("Info.plist", TextFormatKind::Xml),
            ("feed.rss", TextFormatKind::Xml),
            ("updates.atom", TextFormatKind::Xml),
            ("app.config", TextFormatKind::Xml),
            ("app.manifest", TextFormatKind::Xml),
            ("Strings.resx", TextFormatKind::Xml),
            ("icon.svg", TextFormatKind::Xml),
            ("ICON.SVG", TextFormatKind::Xml),
            ("guide.mdown", TextFormatKind::Markdown),
            ("NOTES.MKD", TextFormatKind::Markdown),
        ] {
            let wp = WidePath::from_str_lossless(&format!(r"C:\Docs\{name}"));
            assert_eq!(
                classify_quicklook_kind(&wp, false),
                QuickLookKind::Text,
                "{name} must classify as Text"
            );
            let ext = file_ext_lower(&wp);
            assert_eq!(
                classify_text_format(ext.trim_start_matches('.')),
                expected_fmt,
                "{name} must route to {expected_fmt:?}"
            );
        }
    }

    #[test]
    fn decode_text_preview_handles_cp1252_and_unicode_split_at_cap() {
        // Windows-1252 smart quotes, em-dash, euro sign, and accented letter.
        let cp1252 = b"\x93Hello\x94 \x97 \x80100 caf\xE9";
        let (txt, _, enc) = decode_text_preview_with_cap(cp1252, false).expect("cp1252");
        assert_eq!(enc, "Windows-1252 (assumed)");
        assert_eq!(
            txt,
            "\u{201C}Hello\u{201D} \u{2014} \u{20AC}100 caf\u{00E9}"
        );

        // UTF-8 4-byte emoji split at the cap boundary trims cleanly without U+FFFD.
        let mut utf8_split = b"ok ".to_vec();
        let emoji = "😀".as_bytes(); // 4 bytes
        utf8_split.extend_from_slice(&emoji[..2]);
        let (txt_u8, _, enc_u8) = decode_text_preview_with_cap(&utf8_split, true).expect("utf8");
        assert_eq!(enc_u8, "UTF-8");
        assert_eq!(txt_u8, "ok ");
        assert!(!txt_u8.contains('\u{FFFD}'));

        // UTF-16 LE surrogate pair split at the cap boundary trims only the trailing high surrogate.
        let mut u16_le = vec![0xFFu8, 0xFE];
        for u in "A😀".encode_utf16() {
            u16_le.extend_from_slice(&u.to_le_bytes());
        }
        // Drop the low surrogate (last 2 bytes), leaving only the high surrogate at the cap.
        u16_le.truncate(u16_le.len() - 2);
        let (txt_u16, _, enc_u16) = decode_text_preview_with_cap(&u16_le, true).expect("utf16");
        assert_eq!(enc_u16, "UTF-16 LE");
        assert_eq!(txt_u16, "A");
        assert!(!txt_u16.contains('\u{FFFD}'));
    }

    #[test]
    fn composite_pbgra_blends_transparent_and_soft_edges_without_black_fill() {
        let light_bg = Palette::light().page;
        let dark_bg = Palette::dark().page;
        // Pixel 0: fully transparent (0,0,0,0)
        // Pixel 1: 50% premultiplied white (128,128,128,128)
        // Pixel 2: opaque red (B=0, G=0, R=255, A=255)
        let src = vec![0, 0, 0, 0, 128, 128, 128, 128, 0, 0, 255, 255];

        let on_light = composite_pbgra_over_colorref(&src, light_bg);
        let lb = ((light_bg.0 >> 16) & 0xFF) as u8;
        let lg = ((light_bg.0 >> 8) & 0xFF) as u8;
        let lr = (light_bg.0 & 0xFF) as u8;
        assert_eq!(&on_light[0..4], &[lb, lg, lr, 255]);
        // Semi-transparent white over light background must stay bright (no dark fringe).
        assert!(on_light[4] > 220 && on_light[5] > 220 && on_light[6] > 220);
        // Opaque red preserved byte-for-byte.
        assert_eq!(&on_light[8..12], &[0, 0, 255, 255]);

        let on_dark = composite_pbgra_over_colorref(&src, dark_bg);
        let db = ((dark_bg.0 >> 16) & 0xFF) as u8;
        let dg = ((dark_bg.0 >> 8) & 0xFF) as u8;
        let dr = (dark_bg.0 & 0xFF) as u8;
        assert_eq!(&on_dark[0..4], &[db, dg, dr, 255]);
        assert_eq!(&on_dark[8..12], &[0, 0, 255, 255]);
    }

    #[test]
    fn publish_latest_payload_guards_against_stale_late_results() {
        let gen_counter = AtomicU64::new(5);
        let pending = Mutex::new(None);

        let mk = |g: u64| QuickLookPayload {
            generation: g,
            footer: format!("gen-{g}"),
            content: PreviewContent::Info {
                headline: format!("h-{g}"),
                subline: String::new(),
            },
        };

        // Late stale generation 3 is rejected.
        assert!(!publish_latest_payload(&pending, &gen_counter, mk(3)));
        assert!(pending.lock().unwrap().is_none());

        // Current generation 5 is accepted.
        assert!(publish_latest_payload(&pending, &gen_counter, mk(5)));
        assert_eq!(pending.lock().unwrap().as_ref().unwrap().generation, 5);

        // A late generation 4 cannot overwrite buffered generation 5 even if counter moved.
        assert!(!publish_latest_payload(&pending, &gen_counter, mk(4)));
        assert_eq!(pending.lock().unwrap().as_ref().unwrap().generation, 5);
    }

    #[test]
    fn quicklook_worker_bounds_rapid_stepping_to_latest_generation() {
        let root = std::env::temp_dir().join(format!(
            "lc-ql-worker-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let last_file = root.join("last.txt");
        std::fs::write(&last_file, b"final-preview").unwrap();

        let worker = QuickLookWorker::start();
        let gen_counter = Arc::new(AtomicU64::new(0));
        let pending = Arc::new(Mutex::new(None));

        for i in 1..=20u64 {
            gen_counter.store(i, Ordering::Release);
            worker.submit(QuickLookRequest {
                gen_counter: Arc::clone(&gen_counter),
                pending_payload: Arc::clone(&pending),
                hwnd_raw: 0,
                generation: i,
                palette: Palette::light(),
                style_rev: 0,
                job: QuickLookJob::Load {
                    path: WidePath::from_os_str(last_file.as_os_str()),
                    is_dir: false,
                },
            });
        }

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let got = loop {
            if let Some(p) = pending.lock().unwrap().take()
                && p.generation == 20
            {
                break p;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for latest Quick Look generation"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(got.generation, 20);
        worker.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn worker_shows_an_error_preview_and_keeps_running_after_a_panic() {
        let worker = QuickLookWorker::start();
        let gen_counter = Arc::new(AtomicU64::new(0));
        let pending = Arc::new(Mutex::new(None));
        let run = |generation: u64, job: QuickLookJob| {
            gen_counter.store(generation, Ordering::Release);
            worker.submit(QuickLookRequest {
                gen_counter: Arc::clone(&gen_counter),
                pending_payload: Arc::clone(&pending),
                hwnd_raw: 0,
                generation,
                palette: Palette::light(),
                style_rev: 0,
                job,
            });
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                if let Some(p) = pending.lock().unwrap().take() {
                    break p;
                }
                assert!(std::time::Instant::now() < deadline, "worker stopped");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };

        let failed = run(1, QuickLookJob::Panic);
        assert_eq!(failed.generation, 1);
        assert!(matches!(failed.content, PreviewContent::Info { .. }));

        let next = run(
            2,
            QuickLookJob::Restyle {
                body: "# Next".into(),
                format: TextFormatKind::Markdown,
            },
        );
        assert!(
            matches!(next.content, PreviewContent::RestyledText { rtf } if rtf.contains("Next"))
        );
    }

    /// Dispatches this thread's messages until `done`, or fails after five seconds.
    fn pump_until(ql: &QuickLookWindow, done: impl Fn(&QuickLookInner) -> bool) {
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !done(&ql.inner.borrow()) {
            assert!(
                std::time::Instant::now() < deadline,
                "Quick Look did not reach the expected state"
            );
            let mut msg = MSG::default();
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe {
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn rendered_text_follows_the_palette_even_when_it_changes_while_loading() {
        let root = std::env::temp_dir().join(format!(
            "lc-ql-theme-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("note.md");
        std::fs::write(&file, "# Title\n\nR&D 日本語").unwrap();
        let path = WidePath::from_os_str(file.as_os_str());
        let expected = |palette: &Palette| {
            build_text_rtf(TextFormatKind::Markdown, "# Title\n\nR&D 日本語", palette)
        };
        let (light, dark) = (Palette::light(), Palette::dark());
        assert_ne!(expected(&light), expected(&dark));

        let ql = QuickLookWindow::create_hidden(HWND::default(), light).unwrap();
        ql.show_item(&path, false, "Open");
        // No message has been dispatched, so the light preview is not applied yet.
        ql.update_theme(dark);
        pump_until(&ql, |st| st.text_rtf == expected(&dark));

        // Back-to-back changes while the text is on screen settle on the last one.
        ql.update_theme(light);
        ql.update_theme(dark);
        ql.update_theme(light);
        pump_until(&ql, |st| st.text_rtf == expected(&light));
        assert!(ql.inner.borrow().current_text_active);

        ql.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_pdf_waits_for_the_disk_without_blocking_and_only_while_it_is_shown() {
        let root = std::env::temp_dir().join(format!(
            "lc-ql-pdf-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let file = |name: &str| {
            std::fs::write(root.join(name), b"no real pdf").unwrap();
            WidePath::from_os_str(root.join(name).as_os_str())
        };
        let (first, second) = (file("a.pdf"), file("b.pdf"));
        let ql = QuickLookWindow::create_hidden(HWND::default(), Palette::light()).unwrap();
        let probes = Arc::clone(&ql.inner.borrow().probes);

        let held = crate::jobs::hold_lookups(&probes, &first);
        ql.show_item(&first, false, "Open");
        ql.show_item(&second, false, "Open");
        assert!(ql.inner.borrow().loading);
        drop(held);
        pump_until(&ql, |st| !st.loading);
        assert_eq!(ql.inner.borrow().headline, "b.pdf");
        assert!(ql.inner.borrow().pdf_session.is_some());

        // The answer has arrived but is about something that is no longer shown.
        *ql.inner.borrow().pdf_meta.lock().unwrap() = Some((1, None));
        ql.show_item(&first, false, "Open");
        *ql.inner.borrow().pdf_meta.lock().unwrap() = Some((2, None));
        start_pdf_session(&ql.inner, ql.hwnd());
        assert!(ql.inner.borrow().pdf_session.is_none());
        ql.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_preview_without_a_file_yet_is_painted() {
        let ql =
            QuickLookWindow::create(HWND::default(), Palette::light(), Arc::default()).unwrap();
        let paint = || unsafe {
            let _ = windows::Win32::Graphics::Gdi::UpdateWindow(ql.hwnd());
        };
        ql.show_loading("a.txt");
        paint();
        assert_eq!(ql.shown_text(), None);
        ql.show_message("a.txt", "No preview available", "Too large");
        paint();
        assert!(ql.shown_text().unwrap().contains("Too large"));
        ql.close();
    }

    #[test]
    fn bl088_tab_reaches_every_visible_control_and_shows_where_it_is() {
        use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
        use windows::Win32::UI::WindowsAndMessaging::{UISF_HIDEFOCUS, WM_QUERYUISTATE};
        let ql =
            QuickLookWindow::create(HWND::default(), Palette::light(), Arc::default()).unwrap();
        let (text, toggle, open, close, scrub) = {
            let st = ql.inner.borrow();
            for shown in [st.hwnd_text, st.btn_toggle_view] {
                unsafe {
                    let _ = ShowWindow(shown, SW_SHOW);
                }
            }
            (
                st.hwnd_text,
                st.btn_toggle_view,
                st.btn_open,
                st.btn_close,
                st.hwnd_video_scrub,
            )
        };
        let focus = || unsafe { GetFocus() };
        let press = |vk: VIRTUAL_KEY| ql.handle_keydown(focus(), vk.0);

        // The order on screen, and also out of the text box, which would like to keep the key.
        for want in [text, toggle, open, close, text] {
            assert!(press(VK_TAB));
            assert_eq!(focus(), want);
        }
        let ui_state = unsafe { SendMessageW(open, WM_QUERYUISTATE, None, None) }.0 as u32;
        assert_eq!(ui_state & UISF_HIDEFOCUS, 0, "the focus must be visible");
        for want in [close, open, toggle] {
            assert_eq!(focus_next_control(ql.hwnd, focus(), true), Some(want));
            assert_eq!(focus(), want);
        }

        // Enter and Space work a button only if Tab led there. Without an owner window the
        // messages for opening and closing come to this thread.
        use windows::Win32::UI::WindowsAndMessaging::{MSG, PM_REMOVE, PeekMessageW};
        let sent = || {
            let (mut msg, mut found) = (MSG::default(), Vec::new());
            let (first, last) = (WM_APP_QUICKLOOK_OPEN, WM_APP_QUICKLOOK_CLOSE);
            let (first, last) = (first.min(last), first.max(last));
            while unsafe { PeekMessageW(&mut msg, None, first, last, PM_REMOVE) }.as_bool() {
                found.push(msg.message);
            }
            found
        };
        sent();
        assert!(ql.handle_keydown(close, VK_RETURN.0));
        assert_eq!(sent(), [WM_APP_QUICKLOOK_OPEN]);
        ql.tabbed_to.set(Some(close));
        assert!(ql.handle_keydown(close, VK_RETURN.0));
        assert_eq!(sent(), [WM_APP_QUICKLOOK_CLOSE]);
        ql.tabbed_to.set(Some(open));
        assert!(ql.handle_keydown(open, VK_SPACE.0));
        assert_eq!(sent(), [WM_APP_QUICKLOOK_OPEN]);
        assert!(ql.handle_keydown(open, VK_ESCAPE.0));
        assert_eq!(sent(), [WM_APP_QUICKLOOK_CLOSE]);
        ql.tabbed_to.set(Some(text));
        assert!(ql.handle_keydown(text, VK_SPACE.0));
        assert_eq!(sent(), [WM_APP_QUICKLOOK_CLOSE]);

        assert!(ql.handle_keydown(scrub, VK_LEFT.0), "steps to another item");
        ql.tabbed_to.set(Some(scrub));
        assert!(!ql.handle_keydown(scrub, VK_LEFT.0), "moves the slider");
        ql.close();
    }

    #[test]
    fn a_panic_in_the_window_procedure_does_not_end_the_process() {
        let ql = QuickLookWindow::create_hidden(HWND::default(), Palette::light()).unwrap();
        {
            // WM_CLOSE borrows the state, which panics while it is mutably borrowed.
            let _busy = ql.inner.borrow_mut();
            let res = unsafe { SendMessageW(ql.hwnd, WM_CLOSE, None, None) };
            assert_eq!(res, LRESULT(0));
        }
        ql.close();
    }

    #[test]
    fn zoom_footer_distinguishes_reduced_preview_small_image_and_shell_thumbnail() {
        // 6000x4000 JPEG decoded into 1350x900 bounded preview
        let large = format_zoom_footer(
            "6000 × 4000   |   8.2 MB",
            1350,
            900,
            Some((6000, 4000)),
            false,
        );
        assert!(large.contains("Preview 1:1 (1350×900 of 6000×4000, Z to fit)"));

        // Small 400x300 PNG at true 1:1
        let small = format_zoom_footer("400 × 300   |   12 KB", 400, 300, Some((400, 300)), false);
        assert!(small.ends_with("|   1:1 (Z to fit)"));

        // 512px shell thumbnail fallback
        let thumb = format_zoom_footer("Thumbnail 512 × 384   |   4.0 MB", 512, 384, None, true);
        assert!(thumb.contains("Thumbnail 512×384 (Z to fit)"));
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
