use crate::settings::center_and_clamp_dialog;
use crate::shell::ops_sta::WriteVerb;
use crate::shell::transfer::{
    ConflictDecision, ConflictPrompt, ConflictResolution, TransferControl, TransferPhase,
    TransferSnapshot, format_eta, format_transfer_bytes, format_transfer_speed,
};
use crate::ui::accessibility::focus_next_control;
use crate::ui::theme::{
    Palette, ThemeKind, apply_control_theme, apply_immersive_dark_titlebar, load_app_icon,
    read_text_scale_factor,
};
use std::cell::Cell;
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Once};
use windows::Win32::Foundation::{FILETIME, HINSTANCE, HWND, LPARAM, RECT, SYSTEMTIME, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CLEARTYPE_QUALITY, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW,
    CreatePen, CreateSolidBrush, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_PATH_ELLIPSIS, DT_RIGHT,
    DT_SINGLELINE, DeleteDC, DeleteObject, DrawTextW, EndPaint, FONT_CHARSET, FONT_CLIP_PRECISION,
    FONT_OUTPUT_PRECISION, FillRect, HBRUSH, HDC, HFONT, HPEN, InvalidateRect, PAINTSTRUCT,
    PS_SOLID, RoundRect, SRCCOPY, SelectObject, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::{GetTickCount, GetTickCount64};
use windows::Win32::System::Time::FileTimeToSystemTime;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetKeyState, IsWindowEnabled, SetFocus, VIRTUAL_KEY, VK_CONTROL, VK_RETURN,
    VK_SHIFT, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CreateWindowExW, DefWindowProcW,
    DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetClientRect, GetDlgCtrlID,
    GetLastActivePopup, GetMessageW, GetWindowLongPtrW, HMENU, IDC_ARROW, IDCANCEL, IsChild,
    IsDialogMessageW, IsWindow, KillTimer, LoadCursorW, MSG, PostQuitMessage, RegisterClassExW,
    SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SendMessageW,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
    TranslateMessage, WM_CLOSE, WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLORSTATIC, WM_ERASEBKGND,
    WM_KEYDOWN, WM_KEYUP, WM_NCDESTROY, WM_PAINT, WM_SETFONT, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER,
    WNDCLASSEXW, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_EX_DLGMODALFRAME, WS_MINIMIZEBOX,
    WS_OVERLAPPED, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::PCWSTR;

const IDC_PROGRESS_PAUSE: usize = 3101;
const IDC_PROGRESS_CANCEL: usize = 3102;
const IDT_PROGRESS_POLL: usize = 1;

const ID_CONFLICT_REPLACE: i32 = 3201;
const ID_CONFLICT_KEEPBOTH: i32 = 3202;
const ID_CONFLICT_SKIP: i32 = 3203;
const ID_CONFLICT_CHECK: usize = 3204;
const IDC_CONFLICT_TITLE: i32 = 3210;
const IDC_CONFLICT_SUB: i32 = 3211;
const BM_GETCHECK_MSG: u32 = 0x00F0;
const BST_CHECKED_VAL: isize = 1;
const SS_NOPREFIX_STYLE: u32 = 0x0080;

fn compute_pct(done: u64, total: u64) -> Option<u64> {
    done.saturating_mul(100)
        .checked_div(total)
        .map(|v| v.min(100))
}

fn verb_supports_pause(verb: WriteVerb) -> bool {
    match verb {
        WriteVerb::Copy
        | WriteVerb::Move
        | WriteVerb::PermanentDelete
        | WriteVerb::EmptyRecycleBin
        | WriteVerb::CompressZip
        | WriteVerb::Compress7z
        | WriteVerb::ExtractArchive => true,
        WriteVerb::Recycle
        | WriteVerb::RestoreRecycle
        | WriteVerb::DeleteFromRecycle
        | WriteVerb::Rename
        | WriteVerb::RemoveFolder => false,
    }
}

fn verb_title_noun(verb: WriteVerb) -> &'static str {
    match verb {
        WriteVerb::Copy => "Copying",
        WriteVerb::Move => "Moving",
        WriteVerb::Recycle | WriteVerb::PermanentDelete | WriteVerb::DeleteFromRecycle => {
            "Deleting"
        }
        WriteVerb::EmptyRecycleBin => "Emptying Recycle Bin",
        WriteVerb::RestoreRecycle => "Restoring",
        WriteVerb::CompressZip => "Compressing to ZIP",
        WriteVerb::Compress7z => "Compressing to 7z",
        WriteVerb::ExtractArchive => "Extracting",
        WriteVerb::Rename => "Renaming",
        WriteVerb::RemoveFolder => "Removing folder",
    }
}

fn format_initial_title(verb: WriteVerb) -> String {
    format!("{}… — LightCommander", verb_title_noun(verb))
}

fn verb_scanning_heading(verb: WriteVerb) -> &'static str {
    match verb {
        WriteVerb::Copy => "Scanning items to copy…",
        WriteVerb::Move => "Scanning items to move…",
        WriteVerb::Recycle | WriteVerb::PermanentDelete | WriteVerb::DeleteFromRecycle => {
            "Scanning items to delete…"
        }
        WriteVerb::EmptyRecycleBin => "Preparing to empty Recycle Bin…",
        WriteVerb::RestoreRecycle => "Scanning items to restore…",
        WriteVerb::CompressZip | WriteVerb::Compress7z => "Scanning items to compress…",
        WriteVerb::ExtractArchive => "Scanning archive…",
        WriteVerb::Rename => "Checking items to rename…",
        WriteVerb::RemoveFolder => "Checking the folder…",
    }
}

fn verb_active_heading(verb: WriteVerb) -> &'static str {
    match verb {
        WriteVerb::Copy => "Copying items…",
        WriteVerb::Move => "Moving items…",
        WriteVerb::Recycle => "Deleting items…",
        WriteVerb::PermanentDelete => "Deleting items…",
        WriteVerb::DeleteFromRecycle => "Deleting from Recycle Bin…",
        WriteVerb::EmptyRecycleBin => "Emptying Recycle Bin…",
        WriteVerb::RestoreRecycle => "Restoring items…",
        WriteVerb::CompressZip => "Compressing to ZIP…",
        WriteVerb::Compress7z => "Compressing to 7z…",
        WriteVerb::ExtractArchive => "Extracting archive…",
        WriteVerb::Rename => "Renaming items…",
        WriteVerb::RemoveFolder => "Removing the folder…",
    }
}

fn progress_fraction(snap: &TransferSnapshot) -> (u64, u64) {
    match snap.verb {
        WriteVerb::Copy
        | WriteVerb::Move
        | WriteVerb::CompressZip
        | WriteVerb::Compress7z
        | WriteVerb::ExtractArchive => (snap.bytes_done, snap.bytes_total),
        WriteVerb::Recycle => {
            if snap.phase != TransferPhase::Scanning && snap.bytes_total > 0 {
                (snap.bytes_done, snap.bytes_total)
            } else if snap.phase != TransferPhase::Scanning && snap.files_total > 0 {
                (snap.files_done, snap.files_total)
            } else {
                (0, 0)
            }
        }
        WriteVerb::PermanentDelete
        | WriteVerb::RestoreRecycle
        | WriteVerb::DeleteFromRecycle
        | WriteVerb::EmptyRecycleBin
        | WriteVerb::Rename
        | WriteVerb::RemoveFolder => {
            if snap.phase != TransferPhase::Scanning && snap.files_total > 0 {
                (snap.files_done, snap.files_total)
            } else {
                (0, 0)
            }
        }
    }
}

fn format_stats_left(snap: &TransferSnapshot) -> String {
    match snap.verb {
        WriteVerb::Recycle => {
            if snap.is_cancelled {
                "Cancelling…".to_string()
            } else if snap.phase == TransferPhase::Scanning {
                "Checking sizes…".to_string()
            } else {
                "Moving to Recycle Bin…".to_string()
            }
        }
        WriteVerb::PermanentDelete => {
            if snap.is_cancelled {
                "Cancelling…".to_string()
            } else if snap.is_paused {
                "Paused".to_string()
            } else if snap.phase == TransferPhase::Scanning {
                format!("Discovered {} items…", snap.files_total)
            } else {
                "Deleting permanently…".to_string()
            }
        }
        WriteVerb::DeleteFromRecycle => {
            if snap.is_cancelled {
                "Cancelling…".to_string()
            } else {
                "Deleting permanently…".to_string()
            }
        }
        WriteVerb::EmptyRecycleBin => {
            if snap.is_cancelled {
                "Cancelling…".to_string()
            } else if snap.is_paused {
                "Paused".to_string()
            } else if snap.phase == TransferPhase::Scanning {
                format!("Discovered {} items…", snap.files_total)
            } else if snap.speed_bps.is_finite() && snap.speed_bps >= 1.0 {
                format!(
                    "Emptying Recycle Bin…  •  {} items/s  •  {}",
                    snap.speed_bps.round() as u64,
                    format_eta(snap.eta_secs)
                )
            } else {
                "Emptying Recycle Bin…".to_string()
            }
        }
        WriteVerb::Rename | WriteVerb::RemoveFolder => {
            if snap.is_cancelled {
                "Cancelling…".to_string()
            } else if snap.phase == TransferPhase::Scanning {
                "Checking…".to_string()
            } else {
                format!("{} of {} items", snap.files_done, snap.files_total)
            }
        }
        WriteVerb::RestoreRecycle => {
            if snap.is_cancelled {
                "Cancelling…".to_string()
            } else {
                "Restoring to original location…".to_string()
            }
        }
        WriteVerb::Copy
        | WriteVerb::Move
        | WriteVerb::CompressZip
        | WriteVerb::Compress7z
        | WriteVerb::ExtractArchive => {
            if snap.bytes_total > 0 {
                format!(
                    "{} of {}  •  {}  •  {}",
                    format_transfer_bytes(snap.bytes_done),
                    format_transfer_bytes(snap.bytes_total),
                    format_transfer_speed(snap.speed_bps),
                    if snap.is_paused {
                        "Paused".to_string()
                    } else {
                        format_eta(snap.eta_secs)
                    }
                )
            } else {
                format!("Discovered {} items…", snap.files_total)
            }
        }
    }
}

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn scale_px(dip: i32, dpi: u32) -> i32 {
    (dip * dpi as i32 + 48) / 96
}

fn make_dialog_font(height: i32, weight: u32) -> HFONT {
    let face = wide_z("Segoe UI");
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight as i32,
            0,
            0,
            0,
            FONT_CHARSET(1),
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            CLEARTYPE_QUALITY,
            0,
            PCWSTR(face.as_ptr()),
        )
    }
}

fn format_ft_short(ft_u64: u64) -> String {
    if ft_u64 == 0 {
        return "Unknown date".to_string();
    }
    let ft = FILETIME {
        dwLowDateTime: ft_u64 as u32,
        dwHighDateTime: (ft_u64 >> 32) as u32,
    };
    let mut local = FILETIME::default();
    let mut st = SYSTEMTIME::default();
    unsafe {
        if FileTimeToLocalFileTime(&ft, &mut local).is_ok()
            && FileTimeToSystemTime(&local, &mut st).is_ok()
        {
            let (hour12, ampm) = match st.wHour {
                0 => (12, "am"),
                1..=11 => (st.wHour, "am"),
                12 => (12, "pm"),
                h => (h - 12, "pm"),
            };
            return format!(
                "{:02}/{:02}/{:04} {}:{:02} {ampm}",
                st.wDay, st.wMonth, st.wYear, hour12, st.wMinute
            );
        }
    }
    "Unknown date".to_string()
}

struct ProgressWndState {
    control: Arc<TransferControl>,
    queued_count: Arc<AtomicUsize>,
    palette: Palette,
    dpi: u32,
    brush_page: HBRUSH,
    brush_track: HBRUSH,
    brush_accent: HBRUSH,
    brush_paused: HBRUSH,
    pen_border: HPEN,
    font_title: HFONT,
    font_body: HFONT,
    font_secondary: HFONT,
    btn_pause: HWND,
    btn_cancel: HWND,
    last_paused: bool,
    last_title: String,
}

impl Drop for ProgressWndState {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.brush_page.into());
            let _ = DeleteObject(self.brush_track.into());
            let _ = DeleteObject(self.brush_accent.into());
            let _ = DeleteObject(self.brush_paused.into());
            let _ = DeleteObject(self.pen_border.into());
            let _ = DeleteObject(self.font_title.into());
            let _ = DeleteObject(self.font_body.into());
            let _ = DeleteObject(self.font_secondary.into());
        }
    }
}

/// The progress window appears shortly after a transfer starts, often while the conflict
/// or locked-file dialog is already waiting for an answer. It then has to open behind that
/// dialog, or it would cover it and take the keyboard away.
fn show_progress_window(hwnd: HWND, owner: HWND) {
    unsafe {
        let dialog = GetLastActivePopup(owner);
        if IsWindowEnabled(owner).as_bool() || dialog.is_invalid() || dialog == owner {
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        } else {
            let _ = SetWindowPos(
                hwnd,
                Some(dialog),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }
}

pub struct TransferProgressWindow {
    hwnd: HWND,
    queued_count: Arc<AtomicUsize>,
}

impl TransferProgressWindow {
    #[allow(dead_code)]
    pub fn create(owner: HWND, control: Arc<TransferControl>, palette: Palette) -> Option<Self> {
        Self::create_with_queued(owner, control, palette, 0)
    }

    pub fn create_with_queued(
        owner: HWND,
        control: Arc<TransferControl>,
        palette: Palette,
        initial_queued: usize,
    ) -> Option<Self> {
        let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).ok()?.into() };
        let class_name = wide_z("LightCommanderTransferWnd");

        static REG: Once = Once::new();
        REG.call_once(|| {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(transfer_wnd_proc),
                hInstance: hinst,
                hIcon: load_app_icon(false),
                hIconSm: load_app_icon(true),
                hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            unsafe {
                RegisterClassExW(&wc);
            }
        });

        let dpi = unsafe { GetDpiForWindow(owner) }.max(96);
        let text_scale = read_text_scale_factor();
        let sf = |dip: i32| ((scale_px(dip, dpi) * text_scale as i32 + 50) / 100).max(1);
        let win_w = scale_px(470, dpi);
        let win_h = scale_px(225, dpi);

        let placed = center_and_clamp_dialog(owner, win_w, win_h);
        let x = placed.left;
        let y = placed.top;
        let cw = placed.right - placed.left;
        let ch = placed.bottom - placed.top;

        let snap = control.snapshot();
        let init_title = format_initial_title(snap.verb);
        let title_w = wide_z(&init_title);
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN,
                x,
                y,
                cw,
                ch,
                Some(owner),
                None,
                Some(hinst),
                None,
            )
            .ok()?
        };

        apply_immersive_dark_titlebar(hwnd, &palette);
        let mut client = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut client);
        }
        let client_w = client.right - client.left;
        let client_h = client.bottom - client.top;

        let font_title = make_dialog_font(-sf(16), 600);
        let font_body = make_dialog_font(-sf(13), 400);
        let font_secondary = make_dialog_font(-sf(12), 400);

        let pad = scale_px(18, dpi);
        let btn_w = scale_px(96, dpi);
        let btn_h = scale_px(30, dpi);
        let gap = scale_px(10, dpi);
        let btn_y = client_h - pad - btn_h;
        let cancel_x = client_w - pad - btn_w;
        let pause_x = cancel_x - gap - btn_w;

        let btn_cls = wide_z("BUTTON");
        let pause_lbl = wide_z(if snap.is_paused { "Resume" } else { "Pause" });
        let cancel_lbl = wide_z("Cancel");

        let btn_pause = if verb_supports_pause(snap.verb) {
            unsafe {
                CreateWindowExW(
                    Default::default(),
                    PCWSTR(btn_cls.as_ptr()),
                    PCWSTR(pause_lbl.as_ptr()),
                    WS_CHILD
                        | WS_VISIBLE
                        | WS_TABSTOP
                        | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                            BS_PUSHBUTTON as u32,
                        ),
                    pause_x,
                    btn_y,
                    btn_w,
                    btn_h,
                    Some(hwnd),
                    Some(HMENU(IDC_PROGRESS_PAUSE as *mut _)),
                    Some(hinst),
                    None,
                )
                .unwrap_or_default()
            }
        } else {
            HWND::default()
        };
        let btn_cancel = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(btn_cls.as_ptr()),
                PCWSTR(cancel_lbl.as_ptr()),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_TABSTOP
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_PUSHBUTTON as u32),
                cancel_x,
                btn_y,
                btn_w,
                btn_h,
                Some(hwnd),
                Some(HMENU(IDC_PROGRESS_CANCEL as *mut _)),
                Some(hinst),
                None,
            )
            .unwrap_or_default()
        };

        let is_dark = palette.kind == ThemeKind::Dark;
        for b in [btn_pause, btn_cancel] {
            if !b.is_invalid() {
                apply_control_theme(b, is_dark);
                unsafe {
                    SendMessageW(
                        b,
                        WM_SETFONT,
                        Some(WPARAM(font_body.0 as usize)),
                        Some(LPARAM(0)),
                    );
                }
            }
        }

        let is_paused = snap.is_paused;
        let paused_rgb = if palette.is_high_contrast() {
            palette.disabled
        } else {
            windows::Win32::Foundation::COLORREF(0x002896D2)
        };
        let queued_count = Arc::new(AtomicUsize::new(initial_queued));
        let state = Box::new(ProgressWndState {
            control,
            queued_count: Arc::clone(&queued_count),
            palette,
            dpi,
            brush_page: unsafe { CreateSolidBrush(palette.page) },
            brush_track: unsafe { CreateSolidBrush(palette.bar) },
            brush_accent: unsafe { CreateSolidBrush(palette.focus) },
            brush_paused: unsafe { CreateSolidBrush(paused_rgb) },
            pen_border: unsafe { CreatePen(PS_SOLID, 1, palette.divider) },
            font_title,
            font_body,
            font_secondary,
            btn_pause,
            btn_cancel,
            last_paused: is_paused,
            last_title: init_title,
        });
        let raw_ptr = Box::into_raw(state) as isize;
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_ptr);
            show_progress_window(hwnd, owner);
            SetTimer(Some(hwnd), IDT_PROGRESS_POLL, 65, None);
        }
        Some(Self { hwnd, queued_count })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Tab moves between the buttons and Enter presses the one with the focus. Space does that
    /// without help.
    pub fn handle_keydown(&self, msg_hwnd: HWND, vk: u16) -> bool {
        let is_down = |key: VIRTUAL_KEY| unsafe { GetKeyState(key.0 as i32) } < 0;
        if vk == VK_TAB.0 && !is_down(VK_CONTROL) {
            focus_next_control(self.hwnd, msg_hwnd, is_down(VK_SHIFT));
            return true;
        }
        if vk == VK_RETURN.0 && msg_hwnd != self.hwnd {
            let id = unsafe { GetDlgCtrlID(msg_hwnd) } as usize;
            let button = LPARAM(msg_hwnd.0 as isize);
            unsafe { SendMessageW(self.hwnd, WM_COMMAND, Some(WPARAM(id)), Some(button)) };
            return true;
        }
        false
    }

    pub fn set_queued_count(&self, count: usize) {
        self.queued_count.store(count, Ordering::Relaxed);
    }

    pub fn close(&self) {
        unsafe {
            if IsWindow(Some(self.hwnd)).as_bool() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

unsafe extern "system" fn transfer_wnd_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut ProgressWndState;
    match msg {
        WM_ERASEBKGND => windows::Win32::Foundation::LRESULT(1),
        WM_CTLCOLORBTN if !ptr.is_null() => {
            let st = unsafe { &*ptr };
            unsafe {
                SetBkColor(HDC(w.0 as *mut _), st.palette.page);
            }
            windows::Win32::Foundation::LRESULT(st.brush_page.0 as isize)
        }
        WM_TIMER if !ptr.is_null() && w.0 == IDT_PROGRESS_POLL => {
            let st = unsafe { &mut *ptr };
            let snap = st.control.snapshot();
            if snap.is_paused != st.last_paused {
                st.last_paused = snap.is_paused;
                if !st.btn_pause.is_invalid() {
                    let lbl = wide_z(if snap.is_paused { "Resume" } else { "Pause" });
                    unsafe {
                        let _ = SetWindowTextW(st.btn_pause, PCWSTR(lbl.as_ptr()));
                    }
                }
            }
            let verb_noun = verb_title_noun(snap.verb);
            let (done, total) = progress_fraction(&snap);
            let pct_opt = compute_pct(done, total);
            let next_title = if snap.is_cancelled {
                "Cancelling… — LightCommander".to_string()
            } else if snap.is_paused {
                "Paused — LightCommander".to_string()
            } else if let Some(pct) = pct_opt {
                format!("{pct}% — {verb_noun} — LightCommander")
            } else {
                format!("{verb_noun}… — LightCommander")
            };
            if next_title != st.last_title {
                st.last_title = next_title.clone();
                let w_t = wide_z(&next_title);
                unsafe {
                    let _ = SetWindowTextW(hwnd, PCWSTR(w_t.as_ptr()));
                }
            }
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            windows::Win32::Foundation::LRESULT(0)
        }
        WM_COMMAND if !ptr.is_null() => {
            let st = unsafe { &*ptr };
            let id = w.0 & 0xFFFF;
            if id == IDC_PROGRESS_PAUSE {
                let paused = st.control.toggle_pause();
                if !st.btn_pause.is_invalid() {
                    let lbl = wide_z(if paused { "Resume" } else { "Pause" });
                    unsafe {
                        let _ = SetWindowTextW(st.btn_pause, PCWSTR(lbl.as_ptr()));
                    }
                }
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return windows::Win32::Foundation::LRESULT(0);
            } else if id == IDC_PROGRESS_CANCEL {
                st.control.request_cancel();
                let lbl = wide_z("Cancelling…");
                unsafe {
                    if !st.btn_pause.is_invalid() {
                        let _ = EnableWindow(st.btn_pause, false);
                    }
                    let _ = EnableWindow(st.btn_cancel, false);
                    let _ = SetWindowTextW(st.btn_cancel, PCWSTR(lbl.as_ptr()));
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return windows::Win32::Foundation::LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, w, l) }
        }
        WM_PAINT if !ptr.is_null() => {
            let st = unsafe { &*ptr };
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
            let old_bmp = unsafe { SelectObject(mem_dc, mem_bmp.into()) };

            paint_progress_contents(mem_dc, &rc, st);

            unsafe {
                let _ = BitBlt(hdc, 0, 0, w_px, h_px, Some(mem_dc), 0, 0, SRCCOPY);
                SelectObject(mem_dc, old_bmp);
                let _ = DeleteObject(mem_bmp.into());
                let _ = DeleteDC(mem_dc);
                let _ = EndPaint(hwnd, &ps);
            }
            windows::Win32::Foundation::LRESULT(0)
        }
        WM_CLOSE => {
            if !ptr.is_null() {
                let st = unsafe { &*ptr };
                st.control.request_cancel();
                unsafe {
                    if !st.btn_pause.is_invalid() {
                        let _ = EnableWindow(st.btn_pause, false);
                    }
                    let _ = EnableWindow(st.btn_cancel, false);
                }
            }
            windows::Win32::Foundation::LRESULT(0)
        }
        WM_NCDESTROY => {
            unsafe {
                let _ = KillTimer(Some(hwnd), IDT_PROGRESS_POLL);
            }
            if !ptr.is_null() {
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(ptr));
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, w, l) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

fn draw_text_line(
    hdc: HDC,
    font: HFONT,
    color: windows::Win32::Foundation::COLORREF,
    rect: RECT,
    text: &str,
    flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    let mut r = rect;
    let mut w: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let old_f = SelectObject(hdc, font.into());
        SetTextColor(hdc, color);
        SetBkMode(hdc, TRANSPARENT);
        DrawTextW(hdc, &mut w, &mut r, flags | DT_SINGLELINE | DT_NOPREFIX);
        SelectObject(hdc, old_f);
    }
}

fn paint_progress_contents(hdc: HDC, rc: &RECT, st: &ProgressWndState) {
    let dpi = st.dpi;
    let pad = scale_px(18, dpi);
    let right = rc.right - pad;
    let snap = st.control.snapshot();

    unsafe {
        FillRect(hdc, rc, st.brush_page);
    }

    let heading = if snap.is_cancelled {
        "Cancelling…"
    } else if snap.is_paused {
        "Paused"
    } else if snap.phase == TransferPhase::Scanning {
        verb_scanning_heading(snap.verb)
    } else {
        verb_active_heading(snap.verb)
    };

    let y_title = pad;
    let pct_w = scale_px(58, dpi);
    draw_text_line(
        hdc,
        st.font_title,
        st.palette.text,
        RECT {
            left: pad,
            top: y_title,
            right: right - pct_w,
            bottom: y_title + scale_px(24, dpi),
        },
        heading,
        DT_LEFT | DT_END_ELLIPSIS,
    );

    let (bar_done, bar_total) = progress_fraction(&snap);
    let header_pct = compute_pct(bar_done, bar_total);
    if let Some(pct) = header_pct {
        draw_text_line(
            hdc,
            st.font_title,
            st.palette.focus,
            RECT {
                left: right - pct_w,
                top: y_title,
                right,
                bottom: y_title + scale_px(24, dpi),
            },
            &format!("{pct}%"),
            DT_RIGHT,
        );
    }

    let y_route = y_title + scale_px(28, dpi);
    let route = if !snap.source_dir.is_empty() && !snap.dest_dir.is_empty() {
        format!("From {}  →  {}", snap.source_dir, snap.dest_dir)
    } else if !snap.dest_dir.is_empty() {
        format!("To {}", snap.dest_dir)
    } else if !snap.source_dir.is_empty() {
        format!("From {}", snap.source_dir)
    } else {
        String::new()
    };
    if !route.is_empty() {
        draw_text_line(
            hdc,
            st.font_secondary,
            st.palette.secondary,
            RECT {
                left: pad,
                top: y_route,
                right,
                bottom: y_route + scale_px(18, dpi),
            },
            &route,
            DT_LEFT | DT_PATH_ELLIPSIS,
        );
    }

    let y_item = y_route + scale_px(22, dpi);
    let item_txt = if snap.current_item.is_empty() {
        "Preparing…".to_string()
    } else {
        format!("Name: {}", snap.current_item)
    };
    draw_text_line(
        hdc,
        st.font_body,
        st.palette.text,
        RECT {
            left: pad,
            top: y_item,
            right,
            bottom: y_item + scale_px(20, dpi),
        },
        &item_txt,
        DT_LEFT | DT_END_ELLIPSIS,
    );

    // Progress track & fill
    let bar_top = y_item + scale_px(26, dpi);
    let bar_h = scale_px(12, dpi).max(8);
    let bar_rc = RECT {
        left: pad,
        top: bar_top,
        right,
        bottom: bar_top + bar_h,
    };
    let rad = scale_px(4, dpi).max(2);
    unsafe {
        let old_p = SelectObject(hdc, st.pen_border.into());
        let old_b = SelectObject(hdc, st.brush_track.into());
        let _ = RoundRect(
            hdc,
            bar_rc.left,
            bar_rc.top,
            bar_rc.right,
            bar_rc.bottom,
            rad,
            rad,
        );
        SelectObject(hdc, old_b);
        SelectObject(hdc, old_p);
    }

    let track_w = (bar_rc.right - bar_rc.left - 2).max(0);
    let fill_brush = if snap.is_paused {
        st.brush_paused
    } else {
        st.brush_accent
    };
    if let Some(filled) = (track_w as u64)
        .saturating_mul(bar_done.min(bar_total))
        .checked_div(bar_total)
    {
        let filled = filled as i32;
        if filled > 0 {
            let fill_rc = RECT {
                left: bar_rc.left + 1,
                top: bar_rc.top + 1,
                right: (bar_rc.left + 1 + filled).min(bar_rc.right - 1),
                bottom: bar_rc.bottom - 1,
            };
            unsafe {
                let _ = FillRect(hdc, &fill_rc, fill_brush);
            }
        }
    } else if snap.phase == TransferPhase::Scanning && track_w > 24 {
        let seg_w = (track_w / 4).max(24);
        let cycle = (track_w - seg_w).max(1) as u64;
        let phase_px = ((unsafe { GetTickCount64() } / 25) % cycle) as i32;
        let fill_rc = RECT {
            left: bar_rc.left + 1 + phase_px,
            top: bar_rc.top + 1,
            right: (bar_rc.left + 1 + phase_px + seg_w).min(bar_rc.right - 1),
            bottom: bar_rc.bottom - 1,
        };
        unsafe {
            let _ = FillRect(hdc, &fill_rc, fill_brush);
        }
    }

    // Telemetry line (bytes, speed, ETA) & items counter
    let y_stats = bar_rc.bottom + scale_px(10, dpi);
    let mut stats_left = format_stats_left(&snap);
    let queued = snap
        .queued_count
        .max(st.queued_count.load(Ordering::Relaxed));
    if queued > 0 {
        stats_left.push_str(&format!("  •  {queued} queued"));
    }
    let items_w = scale_px(155, dpi);
    draw_text_line(
        hdc,
        st.font_secondary,
        st.palette.secondary,
        RECT {
            left: pad,
            top: y_stats,
            right: right - items_w,
            bottom: y_stats + scale_px(18, dpi),
        },
        &stats_left,
        DT_LEFT | DT_END_ELLIPSIS,
    );
    if snap.files_total > 0 {
        draw_text_line(
            hdc,
            st.font_secondary,
            st.palette.secondary,
            RECT {
                left: right - items_w,
                top: y_stats,
                right,
                bottom: y_stats + scale_px(18, dpi),
            },
            &format!("{} / {} items", snap.files_done, snap.files_total),
            DT_RIGHT,
        );
    }
}

struct ConflictDlgState {
    palette: Palette,
    brush_page: HBRUSH,
    chk_all: HWND,
    done: Cell<bool>,
    resolution: Cell<ConflictResolution>,
    apply_all: Cell<bool>,
}

unsafe extern "system" fn conflict_dlg_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const ConflictDlgState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, w, l) };
    }
    let st = unsafe { &*ptr };
    match msg {
        WM_ERASEBKGND => {
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut rc);
                FillRect(HDC(w.0 as *mut _), &rc, st.brush_page);
            }
            return windows::Win32::Foundation::LRESULT(1);
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let hdc = HDC(w.0 as *mut _);
            let ctrl = HWND(l.0 as *mut _);
            let id = unsafe { GetDlgCtrlID(ctrl) };
            let color = if id == IDC_CONFLICT_SUB {
                st.palette.secondary
            } else {
                st.palette.text
            };
            unsafe {
                SetTextColor(hdc, color);
                SetBkColor(hdc, st.palette.page);
            }
            return windows::Win32::Foundation::LRESULT(st.brush_page.0 as isize);
        }
        WM_COMMAND => {
            let id = (w.0 & 0xFFFF) as i32;
            let checked = unsafe {
                SendMessageW(st.chk_all, BM_GETCHECK_MSG, None, None).0 == BST_CHECKED_VAL
            };
            match id {
                ID_CONFLICT_REPLACE => {
                    st.resolution.set(ConflictResolution::Replace);
                    st.apply_all.set(checked);
                    st.done.set(true);
                    return windows::Win32::Foundation::LRESULT(0);
                }
                ID_CONFLICT_KEEPBOTH => {
                    st.resolution.set(ConflictResolution::KeepBoth);
                    st.apply_all.set(checked);
                    st.done.set(true);
                    return windows::Win32::Foundation::LRESULT(0);
                }
                ID_CONFLICT_SKIP => {
                    st.resolution.set(ConflictResolution::Skip);
                    st.apply_all.set(checked);
                    st.done.set(true);
                    return windows::Win32::Foundation::LRESULT(0);
                }
                _ if id == IDCANCEL.0 => {
                    st.resolution.set(ConflictResolution::Cancel);
                    st.apply_all.set(false);
                    st.done.set(true);
                    return windows::Win32::Foundation::LRESULT(0);
                }
                _ => {}
            }
        }
        WM_CLOSE => {
            st.resolution.set(ConflictResolution::Cancel);
            st.apply_all.set(false);
            st.done.set(true);
            return windows::Win32::Foundation::LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

fn format_conflict_comparison_tags(
    this_size: u64,
    other_size: u64,
    this_ft: u64,
    other_ft: u64,
) -> String {
    let mut tags = Vec::new();
    if this_ft > 0 && other_ft > 0 && this_ft > other_ft {
        tags.push("Newer");
    }
    if this_size > other_size {
        tags.push("Larger");
    }
    if tags.is_empty() {
        String::new()
    } else {
        format!("  [{}]", tags.join(", "))
    }
}

/// The button that Enter and Space press when the dialog opens. For files it must not
/// overwrite anything; merging folders still asks about each file inside.
fn default_conflict_button(is_folder_merge: bool) -> i32 {
    if is_folder_merge {
        ID_CONFLICT_REPLACE
    } else {
        ID_CONFLICT_SKIP
    }
}

/// How long the conflict dialog ignores the keyboard after it appears.
const CONFLICT_KEY_GUARD_MS: i32 = 500;

/// Drops key presses that were meant for the window the conflict dialog appeared over:
/// everything pressed before the guard time is over, and the repeats and release of a key
/// that was already down.
struct KeyGuard {
    shown_at: u32,
    accepted: HashSet<u16>,
}

impl KeyGuard {
    fn new(shown_at: u32) -> Self {
        Self {
            shown_at,
            accepted: HashSet::new(),
        }
    }

    /// `time` is the message time, so keys that waited in the queue count as pressed early.
    fn accepts(&mut self, vk: u16, is_down: bool, is_repeat: bool, time: u32) -> bool {
        if !is_down {
            return self.accepted.remove(&vk);
        }
        if is_repeat {
            return self.accepted.contains(&vk);
        }
        // Tick counts wrap, so compare the signed distance.
        if (time.wrapping_sub(self.shown_at) as i32) < CONFLICT_KEY_GUARD_MS {
            self.accepted.remove(&vk);
            return false;
        }
        self.accepted.insert(vk);
        true
    }

    fn accepts_message(&mut self, msg: &MSG) -> bool {
        let is_down = matches!(msg.message, WM_KEYDOWN | WM_SYSKEYDOWN);
        if !is_down && !matches!(msg.message, WM_KEYUP | WM_SYSKEYUP) {
            return true;
        }
        let is_repeat = msg.lParam.0 & (1 << 30) != 0;
        self.accepts(msg.wParam.0 as u16, is_down, is_repeat, msg.time)
    }
}

pub fn show_conflict_dialog(
    owner: HWND,
    prompt: &ConflictPrompt,
    palette: &Palette,
) -> ConflictDecision {
    show_conflict_dialog_ex(owner, prompt, prompt.is_folder_merge, palette)
}

pub fn show_conflict_dialog_ex(
    owner: HWND,
    prompt: &ConflictPrompt,
    is_folder_merge: bool,
    palette: &Palette,
) -> ConflictDecision {
    let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
    let class_name = wide_z("LightCommanderConflictWnd");
    static REG: Once = Once::new();
    REG.call_once(|| {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(conflict_dlg_proc),
            hInstance: hinst,
            hIcon: load_app_icon(false),
            hIconSm: load_app_icon(true),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        unsafe {
            RegisterClassExW(&wc);
        }
    });

    let dpi = unsafe { GetDpiForWindow(owner) }.max(96);
    let text_scale = read_text_scale_factor();
    let sf = |dip: i32| ((scale_px(dip, dpi) * text_scale as i32 + 50) / 100).max(1);
    let dlg_w = scale_px(510, dpi);
    let dlg_h = scale_px(268, dpi);
    let placed = center_and_clamp_dialog(owner, dlg_w, dlg_h);
    let x = placed.left;
    let y = placed.top;
    let cw = placed.right - placed.left;
    let ch = placed.bottom - placed.top;

    let title_w = wide_z(if is_folder_merge {
        "Folder Already Exists — LightCommander"
    } else {
        "File Already Exists — LightCommander"
    });
    let hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN,
            x,
            y,
            cw,
            ch,
            Some(owner),
            None,
            Some(hinst),
            None,
        )
    } {
        Ok(h) => h,
        Err(_) => {
            return ConflictDecision {
                resolution: ConflictResolution::Cancel,
                apply_all: false,
            };
        }
    };

    apply_immersive_dark_titlebar(hwnd, palette);
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    let client_w = client.right - client.left;
    let client_h = client.bottom - client.top;

    let brush_page = unsafe { CreateSolidBrush(palette.page) };
    let font_title = make_dialog_font(-sf(15), 600);
    let font_body = make_dialog_font(-sf(13), 400);
    let font_sub = make_dialog_font(-sf(12), 400);
    let is_dark = palette.kind == ThemeKind::Dark;

    let pad = scale_px(18, dpi);
    let inner_w = client_w - pad * 2;
    let static_cls = wide_z("STATIC");
    let btn_cls = wide_z("BUTTON");

    let mk_static = |id: usize, y_pos: i32, h_px: i32, txt: &str, fnt: HFONT| {
        let tw = wide_z(txt);
        let h = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(static_cls.as_ptr()),
                PCWSTR(tw.as_ptr()),
                WS_CHILD
                    | WS_VISIBLE
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(SS_NOPREFIX_STYLE),
                pad,
                y_pos,
                inner_w,
                h_px,
                Some(hwnd),
                Some(HMENU(id as *mut _)),
                Some(hinst),
                None,
            )
            .unwrap_or_default()
        };
        if !h.is_invalid() {
            unsafe {
                SendMessageW(h, WM_SETFONT, Some(WPARAM(fnt.0 as usize)), Some(LPARAM(0)));
            }
        }
    };

    let (head, src_line, dst_line, chk_label, primary_label) = if is_folder_merge {
        (
            format!("Merge folder \"{}\"?", prompt.file_name),
            "A folder with this name already exists at the destination.".to_string(),
            "Files inside with matching names will be prompted separately.".to_string(),
            "Do this for all remaining folder conflicts",
            "Merge",
        )
    } else {
        let src_tags = format_conflict_comparison_tags(
            prompt.src_size,
            prompt.dst_size,
            prompt.src_modified_ft,
            prompt.dst_modified_ft,
        );
        let dst_tags = format_conflict_comparison_tags(
            prompt.dst_size,
            prompt.src_size,
            prompt.dst_modified_ft,
            prompt.src_modified_ft,
        );
        (
            format!("A file named \"{}\" already exists.", prompt.file_name),
            format!(
                "Source: {}  ({}){src_tags}",
                format_transfer_bytes(prompt.src_size),
                format_ft_short(prompt.src_modified_ft)
            ),
            format!(
                "Destination: {}  ({}){dst_tags}",
                format_transfer_bytes(prompt.dst_size),
                format_ft_short(prompt.dst_modified_ft)
            ),
            "Do this for all remaining file conflicts",
            "Replace",
        )
    };

    mk_static(
        IDC_CONFLICT_TITLE as usize,
        pad,
        scale_px(24, dpi),
        &head,
        font_title,
    );
    mk_static(
        IDC_CONFLICT_SUB as usize,
        pad + scale_px(28, dpi),
        scale_px(20, dpi),
        &prompt.dst_path,
        font_sub,
    );
    mk_static(
        3212,
        pad + scale_px(56, dpi),
        scale_px(20, dpi),
        &src_line,
        font_body,
    );
    mk_static(
        3213,
        pad + scale_px(80, dpi),
        scale_px(20, dpi),
        &dst_line,
        font_body,
    );

    let chk_txt = wide_z(chk_label);
    let chk_all = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(btn_cls.as_ptr()),
            PCWSTR(chk_txt.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
            pad,
            pad + scale_px(114, dpi),
            inner_w,
            scale_px(22, dpi),
            Some(hwnd),
            Some(HMENU(ID_CONFLICT_CHECK as *mut _)),
            Some(hinst),
            None,
        )
        .unwrap_or_default()
    };
    if !chk_all.is_invalid() {
        apply_control_theme(chk_all, is_dark);
        unsafe {
            SendMessageW(
                chk_all,
                WM_SETFONT,
                Some(WPARAM(font_body.0 as usize)),
                Some(LPARAM(0)),
            );
        }
    }

    let btn_w = scale_px(100, dpi);
    let btn_h = scale_px(30, dpi);
    let gap = scale_px(8, dpi);
    let btn_y = client_h - pad - btn_h;
    let total_bw = btn_w * 4 + gap * 3;
    let start_x = (client_w - pad - total_bw).max(pad);

    let defs = [
        (ID_CONFLICT_REPLACE, primary_label),
        (ID_CONFLICT_KEEPBOTH, "Keep both"),
        (ID_CONFLICT_SKIP, "Skip"),
        (IDCANCEL.0, "Cancel"),
    ];
    let default_id = default_conflict_button(is_folder_merge);
    let mut default_btn = HWND::default();
    for (i, (id, lbl)) in defs.iter().enumerate() {
        let is_def = *id == default_id;
        let bx = start_x + (i as i32) * (btn_w + gap);
        let lw = wide_z(lbl);
        let style = WS_CHILD
            | WS_VISIBLE
            | WS_TABSTOP
            | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(if is_def {
                BS_DEFPUSHBUTTON as u32
            } else {
                BS_PUSHBUTTON as u32
            });
        let b = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(btn_cls.as_ptr()),
                PCWSTR(lw.as_ptr()),
                style,
                bx,
                btn_y,
                btn_w,
                btn_h,
                Some(hwnd),
                Some(HMENU(*id as usize as *mut _)),
                Some(hinst),
                None,
            )
            .unwrap_or_default()
        };
        if !b.is_invalid() {
            apply_control_theme(b, is_dark);
            unsafe {
                SendMessageW(
                    b,
                    WM_SETFONT,
                    Some(WPARAM(font_body.0 as usize)),
                    Some(LPARAM(0)),
                );
            }
            if is_def {
                default_btn = b;
            }
        }
    }

    let dlg_state = ConflictDlgState {
        palette: *palette,
        brush_page,
        chk_all,
        done: Cell::new(false),
        resolution: Cell::new(ConflictResolution::Cancel),
        apply_all: Cell::new(false),
    };
    let owner_was_enabled = unsafe { IsWindowEnabled(owner).as_bool() };
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &dlg_state as *const _ as isize);
        if owner_was_enabled {
            let _ = EnableWindow(owner, false);
        }
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
        if !default_btn.is_invalid() {
            let _ = SetFocus(Some(default_btn));
        }
    }

    let mut key_guard = KeyGuard::new(unsafe { GetTickCount() });
    let mut msg = MSG::default();
    while !dlg_state.done.get() {
        let gm = unsafe { GetMessageW(&mut msg, None, 0, 0).0 };
        if gm == 0 {
            unsafe {
                PostQuitMessage(msg.wParam.0 as i32);
            }
            break;
        }
        if gm == -1 {
            break;
        }
        let is_for_dialog = msg.hwnd == hwnd || unsafe { IsChild(hwnd, msg.hwnd).as_bool() };
        if is_for_dialog && !key_guard.accepts_message(&msg) {
            continue;
        }
        if unsafe { IsDialogMessageW(hwnd, &msg).as_bool() } {
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        if owner_was_enabled && IsWindow(Some(owner)).as_bool() {
            let _ = EnableWindow(owner, true);
            let _ = SetForegroundWindow(owner);
        }
        let _ = DestroyWindow(hwnd);
        let _ = DeleteObject(brush_page.into());
        let _ = DeleteObject(font_title.into());
        let _ = DeleteObject(font_body.into());
        let _ = DeleteObject(font_sub.into());
    }

    ConflictDecision {
        resolution: dlg_state.resolution.get(),
        apply_all: dlg_state.apply_all.get(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflict_comparison_tags_identify_newer_and_larger() {
        assert_eq!(
            format_conflict_comparison_tags(200, 100, 500, 400),
            "  [Newer, Larger]"
        );
        assert_eq!(
            format_conflict_comparison_tags(100, 200, 500, 400),
            "  [Newer]"
        );
        assert_eq!(
            format_conflict_comparison_tags(200, 100, 400, 500),
            "  [Larger]"
        );
        assert_eq!(format_conflict_comparison_tags(100, 100, 400, 400), "");
    }

    #[test]
    fn conflict_dialog_defaults_to_skip_for_files_only() {
        assert_eq!(default_conflict_button(false), ID_CONFLICT_SKIP);
        assert_eq!(default_conflict_button(true), ID_CONFLICT_REPLACE);
    }

    #[test]
    fn key_guard_drops_keys_meant_for_the_file_list() {
        const ENTER: u16 = 0x0D;
        const SPACE: u16 = 0x20;
        let after = 1000 + CONFLICT_KEY_GUARD_MS as u32;
        let mut guard = KeyGuard::new(1000);

        // Pressed before the dialog was shown, and right after it.
        assert!(!guard.accepts(ENTER, true, false, 990));
        assert!(!guard.accepts(ENTER, true, false, after - 1));
        // Still held when the guard time ends: neither the repeats nor the release count.
        assert!(!guard.accepts(ENTER, true, true, after + 200));
        assert!(!guard.accepts(ENTER, false, false, after + 210));
        // A key held since before the dialog appeared only ever sends repeats.
        assert!(!guard.accepts(SPACE, true, true, after + 300));
        assert!(!guard.accepts(SPACE, false, false, after + 310));

        // New presses work normally, including holding a key down.
        assert!(guard.accepts(SPACE, true, false, after + 400));
        assert!(guard.accepts(SPACE, true, true, after + 430));
        assert!(guard.accepts(SPACE, false, false, after + 440));
        assert!(guard.accepts(ENTER, true, false, after));
    }

    #[test]
    fn key_guard_survives_tick_count_wrap() {
        let shown = u32::MAX - 100;
        let mut guard = KeyGuard::new(shown);
        assert!(!guard.accepts(0x0D, true, false, 50));
        assert!(guard.accepts(0x0D, true, false, CONFLICT_KEY_GUARD_MS as u32));
    }

    fn snap_for(verb: WriteVerb) -> TransferSnapshot {
        TransferSnapshot {
            verb,
            phase: TransferPhase::Transferring,
            source_dir: "C:\\Src".to_string(),
            dest_dir: "Recycle Bin".to_string(),
            current_item: "sample.txt".to_string(),
            files_done: 2,
            files_total: 5,
            bytes_done: 50,
            bytes_total: 100,
            current_file_done: 0,
            current_file_total: 0,
            speed_bps: 0.0,
            eta_secs: None,
            is_paused: false,
            is_cancelled: false,
            queued_count: 0,
        }
    }

    #[test]
    fn bl088_tab_and_enter_work_the_buttons_of_the_transfer_window() {
        use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
        let control = TransferControl::new(WriteVerb::Copy, "C:\\a".into(), "C:\\b".into());
        let palette = Palette::light();
        let window =
            TransferProgressWindow::create(HWND::default(), Arc::clone(&control), palette).unwrap();
        unsafe {
            let _ = SetFocus(Some(window.hwnd()));
        }
        let focus = || unsafe { GetFocus() };
        let id = || unsafe { GetDlgCtrlID(focus()) } as usize;
        assert!(!window.handle_keydown(focus(), VK_RETURN.0));
        for want in [IDC_PROGRESS_PAUSE, IDC_PROGRESS_CANCEL, IDC_PROGRESS_PAUSE] {
            assert!(window.handle_keydown(focus(), VK_TAB.0));
            assert_eq!(id(), want);
        }
        assert!(window.handle_keydown(focus(), VK_RETURN.0));
        assert!(control.is_paused());
        focus_next_control(window.hwnd(), focus(), true);
        assert_eq!(id(), IDC_PROGRESS_CANCEL);
        assert!(window.handle_keydown(focus(), VK_RETURN.0));
        assert!(control.is_cancelled());
        window.close();
    }

    #[test]
    fn delete_and_recycle_verbs_never_display_copying_labels() {
        for verb in [
            WriteVerb::Recycle,
            WriteVerb::PermanentDelete,
            WriteVerb::DeleteFromRecycle,
            WriteVerb::EmptyRecycleBin,
            WriteVerb::RestoreRecycle,
        ] {
            let snap = snap_for(verb);
            let title = format_initial_title(verb);
            let noun = verb_title_noun(verb);
            let scan = verb_scanning_heading(verb);
            let active = verb_active_heading(verb);
            let stats = format_stats_left(&snap);
            for txt in [title.as_str(), noun, scan, active, stats.as_str()] {
                assert!(
                    !txt.to_ascii_lowercase().contains("copy"),
                    "verb {verb:?} unexpectedly showed copy wording in {txt:?}"
                );
            }
            assert!(
                !verb_supports_pause(verb)
                    || matches!(
                        verb,
                        WriteVerb::PermanentDelete | WriteVerb::EmptyRecycleBin
                    )
            );
        }
        assert_eq!(verb_title_noun(WriteVerb::Recycle), "Deleting");
        assert_eq!(verb_active_heading(WriteVerb::Recycle), "Deleting items…");
        assert_eq!(
            format_stats_left(&snap_for(WriteVerb::Recycle)),
            "Moving to Recycle Bin…"
        );

        let mut empty_scan = snap_for(WriteVerb::EmptyRecycleBin);
        empty_scan.phase = TransferPhase::Scanning;
        empty_scan.files_total = 42;
        assert_eq!(format_stats_left(&empty_scan), "Discovered 42 items…");

        let mut empty_paused = snap_for(WriteVerb::EmptyRecycleBin);
        empty_paused.is_paused = true;
        assert_eq!(format_stats_left(&empty_paused), "Paused");

        let mut empty_cancelled = snap_for(WriteVerb::EmptyRecycleBin);
        empty_cancelled.is_cancelled = true;
        assert_eq!(format_stats_left(&empty_cancelled), "Cancelling…");

        let empty_plain = snap_for(WriteVerb::EmptyRecycleBin);
        assert_eq!(format_stats_left(&empty_plain), "Emptying Recycle Bin…");

        let mut empty_rate = snap_for(WriteVerb::EmptyRecycleBin);
        empty_rate.speed_bps = 1250.4;
        empty_rate.eta_secs = Some(90);
        assert_eq!(
            format_stats_left(&empty_rate),
            "Emptying Recycle Bin…  •  1250 items/s  •  1m 30s left"
        );
    }

    #[test]
    fn recycle_progress_and_pause_support_match_verb_semantics() {
        let mut recycle_with_shell_work = snap_for(WriteVerb::Recycle);
        recycle_with_shell_work.bytes_done = 400;
        recycle_with_shell_work.bytes_total = 1000;
        assert_eq!(progress_fraction(&recycle_with_shell_work), (400, 1000));

        let mut recycle_count_fallback = snap_for(WriteVerb::Recycle);
        recycle_count_fallback.bytes_done = 0;
        recycle_count_fallback.bytes_total = 0;
        assert_eq!(progress_fraction(&recycle_count_fallback), (2, 5));

        assert!(verb_supports_pause(WriteVerb::Copy));
        assert!(verb_supports_pause(WriteVerb::Move));
        assert!(verb_supports_pause(WriteVerb::PermanentDelete));
        assert!(!verb_supports_pause(WriteVerb::Recycle));
        assert!(!verb_supports_pause(WriteVerb::RestoreRecycle));
        assert!(!verb_supports_pause(WriteVerb::DeleteFromRecycle));
        assert!(verb_supports_pause(WriteVerb::EmptyRecycleBin));
    }
}
