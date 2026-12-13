use crate::model::location::WidePath;
use crate::settings::clamp_rect_to_monitor;
use crate::shell::companions::{file_ext_lower, is_lightframe_image_ext};
use crate::ui::listview::format_thousands;
use crate::ui::theme::{
    Palette, ThemeKind, apply_control_theme, apply_immersive_dark_titlebar, load_app_icon,
};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::thread;
use windows::Win32::Foundation::{FILETIME, HINSTANCE, HWND, LPARAM, RECT, SYSTEMTIME, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CreateFontW, CreateSolidBrush, DeleteObject, FONT_CHARSET,
    FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FillRect, HBRUSH, HDC, HFONT, HGDIOBJ, SetBkColor,
    SetTextColor,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
    FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM,
    FileTimeToLocalFileTime, FindClose, FindFirstFileW, FindNextFileW, GetFileAttributesExW,
    GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA, WIN32_FIND_DATAW,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Time::FileTimeToSystemTime;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, ES_AUTOHSCROLL, ES_READONLY, GWLP_USERDATA, GetClientRect, GetDlgCtrlID,
    GetMessageW, GetWindowLongPtrW, GetWindowRect, HMENU, IDC_ARROW, IDCANCEL, IDOK,
    IsDialogMessageW, IsWindow, LoadCursorW, MSG, PostMessageW, PostQuitMessage, RegisterClassExW,
    SW_SHOWNORMAL, SendMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowTextW,
    ShowWindow, TranslateMessage, WM_APP, WM_CLOSE, WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLOREDIT,
    WM_CTLCOLORSTATIC, WM_ERASEBKGND, WM_SETFONT, WNDCLASSEXW, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_EX_DLGMODALFRAME, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::PCWSTR;

const WM_APP_PROPS_SIZE: u32 = WM_APP + 61;

const ID_PROPS_SUBTITLE: i32 = 1902;
const ID_PROPS_PATH_EDIT: i32 = 1904;
const ID_PROPS_SIZE_VAL: i32 = 1906;
const ID_PROPS_COPY_BTN: u16 = 1920;
const ID_PROPS_COMPANION_BTN: u16 = 1921;
const ID_PROPS_LABEL_FIRST: i32 = 1950;
const ID_PROPS_LABEL_LAST: i32 = 1969;
const SS_NOPREFIX_STYLE: u32 = 0x0080;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropertiesDialogAction {
    Closed,
    OpenInLightPad,
    OpenInLightFrame,
}

#[derive(Clone, Default)]
struct DirSizeSnapshot {
    files: u64,
    folders: u64,
    bytes: u64,
    done: bool,
}

struct PropsDialogState {
    palette: Palette,
    paper_brush: HBRUSH,
    input_brush: HBRUSH,
    path_edit: HWND,
    size_label: HWND,
    copy_btn: HWND,
    full_path: String,
    companion_action: PropertiesDialogAction,
    dir_size: Arc<Mutex<DirSizeSnapshot>>,
    done: Cell<bool>,
    chosen_action: Cell<PropertiesDialogAction>,
}

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn format_exact_size(bytes: u64) -> String {
    let exact = format_thousands(bytes);
    if bytes < 1024 {
        return format!("{exact} bytes");
    }
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut val = bytes as f64;
    let mut unit = 0usize;
    while val >= 1024.0 && unit + 1 < UNITS.len() {
        val /= 1024.0;
        unit += 1;
    }
    format!("{val:.2} {} ({exact} bytes)", UNITS[unit])
}

fn format_filetime_local(ft: FILETIME) -> String {
    if ft.dwHighDateTime == 0 && ft.dwLowDateTime == 0 {
        return "—".to_string();
    }
    let mut local = FILETIME::default();
    let mut st = SYSTEMTIME::default();
    unsafe {
        if FileTimeToLocalFileTime(&ft, &mut local).is_err() {
            return "—".to_string();
        }
        if FileTimeToSystemTime(&local, &mut st).is_err() {
            return "—".to_string();
        }
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    )
}

fn format_attributes(attrs: u32) -> String {
    let mut parts = Vec::new();
    if (attrs & FILE_ATTRIBUTE_READONLY.0) != 0 {
        parts.push("Read-only");
    }
    if (attrs & FILE_ATTRIBUTE_HIDDEN.0) != 0 {
        parts.push("Hidden");
    }
    if (attrs & FILE_ATTRIBUTE_SYSTEM.0) != 0 {
        parts.push("System");
    }
    if (attrs & FILE_ATTRIBUTE_ARCHIVE.0) != 0 {
        parts.push("Archive");
    }
    if (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        parts.push("Reparse point");
    }
    if parts.is_empty() {
        "Normal".to_string()
    } else {
        parts.join(", ")
    }
}

fn measure_dir_no_follow(
    dir: &WidePath,
    cancel: &AtomicBool,
    shared: &Arc<Mutex<DirSizeSnapshot>>,
    notify_hwnd: isize,
    last_post: &mut std::time::Instant,
) {
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    let star = [b'*' as u16];
    let pattern = dir.join_child(&star).to_extended_wide_z();
    let mut find = WIN32_FIND_DATAW::default();
    let Ok(handle) = (unsafe { FindFirstFileW(PCWSTR(pattern.as_ptr()), &mut find) }) else {
        return;
    };

    let mut subdirs = Vec::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let name_len = find
            .cFileName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(find.cFileName.len());
        let name = &find.cFileName[..name_len];
        let is_dot = name == [b'.' as u16] || name == [b'.' as u16, b'.' as u16];
        if !is_dot && !name.is_empty() {
            let is_dir = (find.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
            let is_reparse = (find.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;
            if is_dir {
                if let Ok(mut snap) = shared.lock() {
                    snap.folders += 1;
                }
                if !is_reparse {
                    subdirs.push(dir.join_child(name));
                }
            } else {
                let sz = ((find.nFileSizeHigh as u64) << 32) | (find.nFileSizeLow as u64);
                if let Ok(mut snap) = shared.lock() {
                    snap.files += 1;
                    snap.bytes = snap.bytes.saturating_add(sz);
                }
            }
            if last_post.elapsed().as_millis() >= 120 {
                *last_post = std::time::Instant::now();
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(notify_hwnd as *mut _)),
                        WM_APP_PROPS_SIZE,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        }
        if unsafe { FindNextFileW(handle, &mut find) }.is_err() {
            break;
        }
    }
    unsafe {
        let _ = FindClose(handle);
    }

    for sub in subdirs {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        measure_dir_no_follow(&sub, cancel, shared, notify_hwnd, last_post);
    }
}

fn copy_text_to_clipboard(owner: HWND, text: &str) -> bool {
    const CF_UNICODETEXT_ID: u32 = 13;
    let wide = wide_z(text);
    let bytes = wide.len() * 2;
    unsafe {
        if OpenClipboard(Some(owner)).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let mut ok = false;
        if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) {
            let ptr = GlobalLock(hmem) as *mut u16;
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                let _ = GlobalUnlock(hmem);
                ok = SetClipboardData(
                    CF_UNICODETEXT_ID,
                    Some(windows::Win32::Foundation::HANDLE(hmem.0)),
                )
                .is_ok();
            }
        }
        let _ = CloseClipboard();
        ok
    }
}

unsafe extern "system" fn props_dialog_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const PropsDialogState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, w, l) };
    }
    let state = unsafe { &*ptr };
    match msg {
        WM_ERASEBKGND => {
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut rc);
                FillRect(HDC(w.0 as *mut _), &rc, state.paper_brush);
            }
            windows::Win32::Foundation::LRESULT(1)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
            let hdc = HDC(w.0 as *mut _);
            let ctrl = HWND(l.0 as *mut _);
            if ctrl == state.path_edit {
                unsafe {
                    SetTextColor(hdc, state.palette.text);
                    SetBkColor(hdc, state.palette.input_bg);
                }
                windows::Win32::Foundation::LRESULT(state.input_brush.0 as isize)
            } else {
                let id = unsafe { GetDlgCtrlID(ctrl) };
                let color = if id == ID_PROPS_SUBTITLE
                    || (ID_PROPS_LABEL_FIRST..=ID_PROPS_LABEL_LAST).contains(&id)
                {
                    state.palette.secondary
                } else {
                    state.palette.text
                };
                unsafe {
                    SetTextColor(hdc, color);
                    SetBkColor(hdc, state.palette.page);
                }
                windows::Win32::Foundation::LRESULT(state.paper_brush.0 as isize)
            }
        }
        WM_CTLCOLORBTN => {
            unsafe {
                SetBkColor(HDC(w.0 as *mut _), state.palette.page);
            }
            windows::Win32::Foundation::LRESULT(state.paper_brush.0 as isize)
        }
        WM_APP_PROPS_SIZE => {
            if let Ok(snap) = state.dir_size.lock() {
                let status = if snap.done {
                    format!(
                        "{} — {} files, {} folders",
                        format_exact_size(snap.bytes),
                        format_thousands(snap.files),
                        format_thousands(snap.folders)
                    )
                } else {
                    format!(
                        "Calculating… {} ({} files, {} folders)",
                        format_exact_size(snap.bytes),
                        format_thousands(snap.files),
                        format_thousands(snap.folders)
                    )
                };
                let wz = wide_z(&status);
                unsafe {
                    let _ = SetWindowTextW(state.size_label, PCWSTR(wz.as_ptr()));
                }
            }
            windows::Win32::Foundation::LRESULT(0)
        }
        WM_COMMAND => {
            let id = (w.0 & 0xFFFF) as i32;
            if id == IDOK.0 || id == IDCANCEL.0 {
                state.chosen_action.set(PropertiesDialogAction::Closed);
                state.done.set(true);
                return windows::Win32::Foundation::LRESULT(0);
            } else if id == ID_PROPS_COPY_BTN as i32 {
                if copy_text_to_clipboard(hwnd, &state.full_path) {
                    let copied = wide_z("Copied!");
                    unsafe {
                        let _ = SetWindowTextW(state.copy_btn, PCWSTR(copied.as_ptr()));
                    }
                }
                return windows::Win32::Foundation::LRESULT(0);
            } else if id == ID_PROPS_COMPANION_BTN as i32 {
                state.chosen_action.set(state.companion_action);
                state.done.set(true);
                return windows::Win32::Foundation::LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, w, l) }
        }
        WM_CLOSE => {
            state.chosen_action.set(PropertiesDialogAction::Closed);
            state.done.set(true);
            windows::Win32::Foundation::LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

fn create_dialog_font(face: &str, height: i32, weight: i32) -> HFONT {
    let face_w = wide_z(face);
    unsafe {
        CreateFontW(
            -height,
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

pub fn show_properties_dialog(
    owner: HWND,
    path: &WidePath,
    palette: &Palette,
    lightpad_available: bool,
    lightframe_available: bool,
) -> PropertiesDialogAction {
    static REGISTER: Once = Once::new();
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
    let class_name = wide_z("LightCommanderPropertiesDialog");
    REGISTER.call_once(|| {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(props_dialog_proc),
            hInstance: instance,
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

    let ext = path.to_extended_wide_z();
    let mut fad = WIN32_FILE_ATTRIBUTE_DATA::default();
    let has_info = unsafe {
        GetFileAttributesExW(
            PCWSTR(ext.as_ptr()),
            GetFileExInfoStandard,
            &mut fad as *mut _ as *mut _,
        )
        .is_ok()
    };
    let attrs = if has_info { fad.dwFileAttributes } else { 0 };
    let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
    let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;
    let file_size = ((fad.nFileSizeHigh as u64) << 32) | (fad.nFileSizeLow as u64);

    let name = path.display_name();
    let full_path = path.to_string_lossy();
    let location = path
        .parent()
        .map(|p| p.to_string_lossy())
        .unwrap_or_else(|| "This PC".to_string());

    let ext_lower = file_ext_lower(path);
    let type_desc = if is_dir && is_reparse {
        "Directory Junction / SymLink".to_string()
    } else if is_dir {
        "File folder".to_string()
    } else if is_reparse {
        "Symbolic link".to_string()
    } else if ext_lower.is_empty() {
        "File".to_string()
    } else {
        format!("{} File (.{})", ext_lower.to_ascii_uppercase(), ext_lower)
    };

    let (companion_action, companion_label) = if !is_dir && is_lightframe_image_ext(&ext_lower) {
        if lightframe_available {
            (
                PropertiesDialogAction::OpenInLightFrame,
                Some("Open in LightFrame"),
            )
        } else {
            (PropertiesDialogAction::Closed, None)
        }
    } else if !is_dir {
        if lightpad_available {
            (
                PropertiesDialogAction::OpenInLightPad,
                Some("Open in LightPad"),
            )
        } else {
            (PropertiesDialogAction::Closed, None)
        }
    } else if lightframe_available {
        (
            PropertiesDialogAction::OpenInLightFrame,
            Some("Open folder in LightFrame"),
        )
    } else {
        (PropertiesDialogAction::Closed, None)
    };

    let dpi = if !owner.0.is_null() {
        let d = unsafe { GetDpiForWindow(owner) };
        if d > 0 { d } else { 96 }
    } else {
        96
    };
    let s = |v: i32| ((v * dpi as i32 + 48) / 96).max(1);
    let win_w = s(500);
    let win_h = s(404);

    let (x, y) = if !owner.0.is_null() && unsafe { IsWindow(Some(owner)).as_bool() } {
        let mut owner_rect = RECT::default();
        if unsafe { GetWindowRect(owner, &mut owner_rect).is_ok() } {
            let cx = owner_rect.left + ((owner_rect.right - owner_rect.left) - win_w) / 2;
            let cy = owner_rect.top + ((owner_rect.bottom - owner_rect.top) - win_h) / 2;
            let (clamped_x, clamped_y, _, _) = clamp_rect_to_monitor(cx, cy, win_w, win_h);
            (clamped_x, clamped_y)
        } else {
            (CW_USEDEFAULT, CW_USEDEFAULT)
        }
    } else {
        (CW_USEDEFAULT, CW_USEDEFAULT)
    };

    let title_w = wide_z(&format!("{name} Properties"));
    let Ok(dlg) = (unsafe {
        CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            WS_POPUP | WS_CAPTION | WS_SYSMENU,
            x,
            y,
            win_w,
            win_h,
            Some(owner),
            None,
            Some(instance),
            None,
        )
    }) else {
        return PropertiesDialogAction::Closed;
    };

    let dark = palette.kind == ThemeKind::Dark;
    let paper_brush = unsafe { CreateSolidBrush(palette.page) };
    let input_brush = unsafe { CreateSolidBrush(palette.input_bg) };
    let title_font = create_dialog_font("Segoe UI", s(17), 600);
    let body_font = create_dialog_font("Segoe UI", s(13), 400);

    apply_immersive_dark_titlebar(dlg, palette);

    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(dlg, &mut client);
    }
    let cw = client.right - client.left;
    let ch = client.bottom - client.top;
    let margin = s(18);
    let inner_w = (cw - margin * 2).max(1);
    let label_w = s(92);
    let val_x = margin + label_w;
    let val_w = (cw - margin - val_x).max(s(120));

    let cls_static = wide_z("STATIC");
    let cls_edit = wide_z("EDIT");
    let cls_button = wide_z("BUTTON");

    let mut controls_body = Vec::new();
    let title_w_txt = wide_z(&name);
    let subtitle_w_txt = wide_z(&type_desc);
    let title_lbl = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_static.as_ptr()),
            PCWSTR(title_w_txt.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(SS_NOPREFIX_STYLE),
            margin,
            s(14),
            inner_w,
            s(24),
            Some(dlg),
            Some(HMENU(1901 as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    let subtitle_lbl = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_static.as_ptr()),
            PCWSTR(subtitle_w_txt.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(SS_NOPREFIX_STYLE),
            margin,
            s(40),
            inner_w,
            s(20),
            Some(dlg),
            Some(HMENU(ID_PROPS_SUBTITLE as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    controls_body.push(subtitle_lbl);

    let initial_size_str = if !has_info {
        "Unavailable".to_string()
    } else if is_dir && is_reparse {
        "Directory junction (target not traversed)".to_string()
    } else if is_dir {
        "Calculating…".to_string()
    } else {
        format_exact_size(file_size)
    };

    let created_str = if has_info {
        format_filetime_local(fad.ftCreationTime)
    } else {
        "—".to_string()
    };
    let modified_str = if has_info {
        format_filetime_local(fad.ftLastWriteTime)
    } else {
        "—".to_string()
    };
    let accessed_str = if has_info {
        format_filetime_local(fad.ftLastAccessTime)
    } else {
        "—".to_string()
    };
    let attrs_str = if has_info {
        format_attributes(attrs)
    } else {
        "—".to_string()
    };

    let mut y_cur = s(74);
    let row_step = s(28);

    // Path edit row (selectable / copyable)
    let path_lbl_txt = wide_z("Full path:");
    let path_val_txt = wide_z(&full_path);
    let lbl_path = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_static.as_ptr()),
            PCWSTR(path_lbl_txt.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(SS_NOPREFIX_STYLE),
            margin,
            y_cur + s(3),
            label_w,
            s(20),
            Some(dlg),
            Some(HMENU(ID_PROPS_LABEL_FIRST as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    let path_edit = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_edit.as_ptr()),
            PCWSTR(path_val_txt.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | WS_BORDER
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                    (ES_AUTOHSCROLL | ES_READONLY) as u32,
                ),
            val_x,
            y_cur,
            val_w,
            s(24),
            Some(dlg),
            Some(HMENU(ID_PROPS_PATH_EDIT as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    controls_body.push(lbl_path);
    controls_body.push(path_edit);
    y_cur += s(34);

    let rows: [(&str, &str, i32); 6] = [
        ("Location:", &location, 1960),
        ("Size:", &initial_size_str, ID_PROPS_SIZE_VAL),
        ("Created:", &created_str, 1961),
        ("Modified:", &modified_str, 1962),
        ("Accessed:", &accessed_str, 1963),
        ("Attributes:", &attrs_str, 1964),
    ];

    let mut size_label = HWND::default();
    for (idx, (lbl, val, val_id)) in rows.iter().enumerate() {
        let lbl_w = wide_z(lbl);
        let val_w_txt = wide_z(val);
        let lbl_hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(cls_static.as_ptr()),
                PCWSTR(lbl_w.as_ptr()),
                WS_CHILD
                    | WS_VISIBLE
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(SS_NOPREFIX_STYLE),
                margin,
                y_cur,
                label_w,
                s(20),
                Some(dlg),
                Some(HMENU(
                    (ID_PROPS_LABEL_FIRST + 1 + idx as i32) as isize as *mut _,
                )),
                Some(instance),
                None,
            )
            .unwrap_or_default()
        };
        let val_hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(cls_static.as_ptr()),
                PCWSTR(val_w_txt.as_ptr()),
                WS_CHILD
                    | WS_VISIBLE
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(SS_NOPREFIX_STYLE),
                val_x,
                y_cur,
                val_w,
                s(20),
                Some(dlg),
                Some(HMENU(*val_id as isize as *mut _)),
                Some(instance),
                None,
            )
            .unwrap_or_default()
        };
        if *val_id == ID_PROPS_SIZE_VAL {
            size_label = val_hwnd;
        }
        controls_body.push(lbl_hwnd);
        controls_body.push(val_hwnd);
        y_cur += row_step;
    }

    let btn_y = ch - s(42);
    let btn_h = s(28);
    let copy_w = s(96);
    let close_w = s(86);
    let close_x = cw - margin - close_w;

    let txt_copy = wide_z("Copy Path");
    let txt_close = wide_z("Close");
    let copy_btn = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_button.as_ptr()),
            PCWSTR(txt_copy.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_PUSHBUTTON as u32),
            margin,
            btn_y,
            copy_w,
            btn_h,
            Some(dlg),
            Some(HMENU(ID_PROPS_COPY_BTN as usize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    controls_body.push(copy_btn);

    if let Some(comp_txt) = companion_label {
        let comp_w = s(172);
        let txt_comp = wide_z(comp_txt);
        let comp_btn = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(cls_button.as_ptr()),
                PCWSTR(txt_comp.as_ptr()),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_TABSTOP
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_PUSHBUTTON as u32),
                margin + copy_w + s(8),
                btn_y,
                comp_w,
                btn_h,
                Some(dlg),
                Some(HMENU(ID_PROPS_COMPANION_BTN as usize as *mut _)),
                Some(instance),
                None,
            )
            .unwrap_or_default()
        };
        controls_body.push(comp_btn);
    }

    let close_btn = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_button.as_ptr()),
            PCWSTR(txt_close.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
            close_x,
            btn_y,
            close_w,
            btn_h,
            Some(dlg),
            Some(HMENU(IDOK.0 as usize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    controls_body.push(close_btn);

    unsafe {
        if !title_lbl.0.is_null() {
            let _ = SendMessageW(
                title_lbl,
                WM_SETFONT,
                Some(WPARAM(title_font.0 as usize)),
                Some(LPARAM(0)),
            );
        }
        for ctrl in controls_body {
            if !ctrl.0.is_null() {
                let _ = SendMessageW(
                    ctrl,
                    WM_SETFONT,
                    Some(WPARAM(body_font.0 as usize)),
                    Some(LPARAM(0)),
                );
                apply_control_theme(ctrl, dark);
            }
        }
    }

    let dir_size = Arc::new(Mutex::new(DirSizeSnapshot::default()));
    let cancel_worker = Arc::new(AtomicBool::new(false));
    let worker_handle = if has_info && is_dir && !is_reparse {
        let dir_clone = path.clone();
        let cancel_clone = Arc::clone(&cancel_worker);
        let size_clone = Arc::clone(&dir_size);
        let dlg_raw = dlg.0 as isize;
        Some(thread::spawn(move || {
            let mut last = std::time::Instant::now();
            measure_dir_no_follow(&dir_clone, &cancel_clone, &size_clone, dlg_raw, &mut last);
            if !cancel_clone.load(Ordering::Relaxed) {
                if let Ok(mut snap) = size_clone.lock() {
                    snap.done = true;
                }
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(dlg_raw as *mut _)),
                        WM_APP_PROPS_SIZE,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        }))
    } else {
        None
    };

    let state = PropsDialogState {
        palette: *palette,
        paper_brush,
        input_brush,
        path_edit,
        size_label,
        copy_btn,
        full_path,
        companion_action,
        dir_size,
        done: Cell::new(false),
        chosen_action: Cell::new(PropertiesDialogAction::Closed),
    };
    unsafe {
        SetWindowLongPtrW(
            dlg,
            GWLP_USERDATA,
            &state as *const PropsDialogState as isize,
        );
    }

    let was_enabled = !owner.0.is_null() && unsafe { IsWindowEnabled(owner).as_bool() };
    if !owner.0.is_null() {
        unsafe {
            let _ = EnableWindow(owner, false);
        }
    }
    unsafe {
        let _ = ShowWindow(dlg, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(dlg);
        if !close_btn.0.is_null() {
            let _ = SetFocus(Some(close_btn));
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
        if !unsafe { IsDialogMessageW(dlg, &msg).as_bool() } {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    cancel_worker.store(true, Ordering::Release);
    let chosen = state.chosen_action.get();
    if was_enabled {
        unsafe {
            let _ = EnableWindow(owner, true);
        }
    }
    unsafe {
        SetWindowLongPtrW(dlg, GWLP_USERDATA, 0);
        let _ = DestroyWindow(dlg);
        if !owner.0.is_null() && IsWindow(Some(owner)).as_bool() {
            let _ = SetForegroundWindow(owner);
        }
        for obj in [
            HGDIOBJ(paper_brush.0),
            HGDIOBJ(input_brush.0),
            HGDIOBJ(title_font.0),
            HGDIOBJ(body_font.0),
        ] {
            if !obj.0.is_null() {
                let _ = DeleteObject(obj);
            }
        }
    }
    if let Some(h) = worker_handle {
        let _ = h.join();
    }
    chosen
}
