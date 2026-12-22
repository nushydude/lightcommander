use crate::jobs::{PathProbes, ProbeKey, ProbeStep};
use crate::model::entry::is_name_surrogate_reparse;
use crate::model::location::WidePath;
use crate::settings::center_and_clamp_dialog;
use crate::shell::companions::{
    file_ext_lower, is_drive_root, is_lightframe_folder_allowed, is_lightframe_image_ext,
    is_lightpad_candidate_path,
};
use crate::ui::listview::format_thousands;
use crate::ui::message_dialog::{
    MessageButtons, MessageDialogOptions, MessageIcon, MessageResult, show_message_dialog_palette,
};
use crate::ui::theme::{
    Palette, ThemeKind, apply_control_theme, apply_immersive_dark_titlebar, load_app_icon,
    read_text_scale_factor,
};
use std::cell::{Cell, RefCell};
use std::io::Read;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::thread;
use windows::Win32::Foundation::{
    CloseHandle, FILETIME, HINSTANCE, HWND, LPARAM, RECT, SYSTEMTIME, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CreateFontW, CreateSolidBrush, DeleteObject, FONT_CHARSET,
    FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FillRect, HBRUSH, HDC, HFONT, HGDIOBJ,
    RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RedrawWindow, SetBkColor, SetTextColor,
};
use windows::Win32::Security::Cryptography::{
    BCRYPT_ALG_HANDLE, BCRYPT_HASH_HANDLE, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS,
    BCRYPT_SHA256_ALGORITHM, BCryptCloseAlgorithmProvider, BCryptCreateHash, BCryptDestroyHash,
    BCryptFinishHash, BCryptHashData, BCryptOpenAlgorithmProvider,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
    FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAGS_AND_ATTRIBUTES, FILE_NAME_NORMALIZED, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FileTimeToLocalFileTime, FindClose, FindFirstFileW,
    FindNextFileW, GetDiskFreeSpaceExW, GetFileAttributesExW, GetFileExInfoStandard,
    GetFinalPathNameByHandleW, GetVolumeInformationW, OPEN_EXISTING, SetFileAttributesW,
    WIN32_FILE_ATTRIBUTE_DATA, WIN32_FIND_DATAW,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Time::FileTimeToSystemTime;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, IsWindowEnabled, SetFocus,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CreateWindowExW, DefWindowProcW,
    DestroyWindow, DispatchMessageW, ES_AUTOHSCROLL, ES_READONLY, GW_CHILD, GWLP_USERDATA,
    GetClientRect, GetDlgCtrlID, GetDlgItem, GetMessageW, GetWindow, GetWindowLongPtrW,
    GetWindowRect, HMENU, IDC_ARROW, IDCANCEL, IDOK, IsChild, IsDialogMessageW, IsWindow,
    IsWindowVisible, LoadCursorW, MSG, PostMessageW, PostQuitMessage, RegisterClassExW,
    SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SendMessageW, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage, WM_APP,
    WM_CLOSE, WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_ERASEBKGND,
    WM_SETFONT, WM_SETREDRAW, WNDCLASSEXW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_DLGMODALFRAME,
    WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::PCWSTR;

const WM_APP_PROPS_SIZE: u32 = WM_APP + 61;
const WM_APP_PROPS_HASH: u32 = WM_APP + 62;
const WM_APP_PROPS_INFO: u32 = WM_APP + 63;

const LOADING: &str = "Loading…";

const ID_PROPS_SUBTITLE: i32 = 1902;
const ID_PROPS_PATH_EDIT: i32 = 1904;
const ID_PROPS_TARGET_EDIT: i32 = 1905;
const ID_PROPS_SIZE_VAL: i32 = 1906;
const ID_PROPS_HASH_EDIT: i32 = 1907;
const ID_PROPS_CHK_READONLY: i32 = 1910;
const ID_PROPS_CHK_HIDDEN: i32 = 1911;
const ID_PROPS_COPY_BTN: u16 = 1920;
const ID_PROPS_COMPANION_BTN: u16 = 1921;
const ID_PROPS_WINPROPS_BTN: u16 = 1922;
const ID_PROPS_HASH_BTN: u16 = 1923;
const ID_PROPS_LABEL_FIRST: i32 = 1950;
const ID_PROPS_LABEL_LAST: i32 = 1979;
const SS_NOPREFIX_STYLE: u32 = 0x0080;
const BM_GETCHECK_MSG: u32 = 0x00F0;
const BM_SETCHECK_MSG: u32 = 0x00F1;
const BST_CHECKED_VAL: isize = 1;
const BST_UNCHECKED_VAL: isize = 0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PropertiesDialogAction {
    #[default]
    Closed,
    OpenInLightPad,
    OpenInLightFrame,
    OpenWindowsProperties,
}

#[derive(Clone, Default)]
struct DirSizeSnapshot {
    files: u64,
    folders: u64,
    bytes: u64,
    done: bool,
}

#[derive(Clone, Default)]
struct HashSnapshot {
    running: bool,
    result: Option<Result<String, String>>,
}

/// What the disk says about the item. Reading it may take long, so the dialog opens without it.
#[derive(Clone, Default)]
struct PropsInfo {
    has_info: bool,
    data: WIN32_FILE_ATTRIBUTE_DATA,
    is_name_surrogate: bool,
    drive_label: String,
    drive_fs: String,
    drive_space: Option<(u64, u64)>,
}

/// Answers on their way to the dialog.
#[derive(Default)]
struct PropsAnswers {
    info: Option<PropsInfo>,
    /// Where a link leads, or that it could not be followed.
    link_target: Option<Option<String>>,
}

/// The controls and what they were filled with. Replaced when the item has been read.
#[derive(Clone, Copy, Default)]
struct PropsControls {
    path_edit: HWND,
    target_edit: HWND,
    hash_edit: HWND,
    size_label: HWND,
    copy_btn: HWND,
    hash_btn: HWND,
    close_btn: HWND,
    chk_readonly: HWND,
    chk_hidden: HWND,
    initial_attrs: u32,
    can_edit_attrs: bool,
    companion_action: PropertiesDialogAction,
}

struct PropsDialogState {
    owner: HWND,
    palette: Palette,
    paper_brush: HBRUSH,
    input_brush: HBRUSH,
    title_font: HFONT,
    body_font: HFONT,
    dpi: u32,
    lightpad_available: bool,
    lightframe_available: bool,
    placed: Cell<RECT>,
    controls: Cell<PropsControls>,
    target_path: WidePath,
    full_path: String,
    answers: Arc<Mutex<PropsAnswers>>,
    dir_size: Arc<Mutex<DirSizeSnapshot>>,
    hash_state: Arc<Mutex<HashSnapshot>>,
    cancel_workers: Arc<AtomicBool>,
    computed_hash: RefCell<Option<String>>,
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

fn format_extra_attributes(attrs: u32, is_name_surrogate: bool) -> String {
    let mut parts = Vec::new();
    if (attrs & FILE_ATTRIBUTE_SYSTEM.0) != 0 {
        parts.push("System");
    }
    if (attrs & FILE_ATTRIBUTE_ARCHIVE.0) != 0 {
        parts.push("Archive");
    }
    if is_name_surrogate {
        parts.push("Reparse link");
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("({})", parts.join(", "))
    }
}

fn query_reparse_tag(path: &WidePath) -> u32 {
    let ext = path.to_extended_wide_z();
    let mut find = WIN32_FIND_DATAW::default();
    let Ok(handle) = (unsafe { FindFirstFileW(PCWSTR(ext.as_ptr()), &mut find) }) else {
        return 0;
    };
    let tag = find.dwReserved0;
    unsafe {
        let _ = FindClose(handle);
    }
    tag
}

fn resolve_reparse_target(path: &WidePath) -> Option<String> {
    let ext = path.to_extended_wide_z();
    let handle = unsafe {
        CreateFileW(
            PCWSTR(ext.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .ok()?
    };
    let mut buf = vec![0u16; 1024];
    let len = unsafe { GetFinalPathNameByHandleW(handle, &mut buf, FILE_NAME_NORMALIZED) } as usize;
    unsafe {
        let _ = CloseHandle(handle);
    }
    if len == 0 || len >= buf.len() {
        return None;
    }
    let raw = String::from_utf16_lossy(&buf[..len]);
    let clean = raw
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| raw.strip_prefix(r"\\?\").map(|s| s.to_string()))
        .unwrap_or(raw);
    Some(clean)
}

fn query_drive_volume_info(root: &WidePath) -> (String, String, Option<(u64, u64)>) {
    let mut root_s = root.to_string_lossy();
    if !root_s.ends_with('\\') {
        root_s.push('\\');
    }
    let root_z = wide_z(&root_s);
    let mut vol_buf = [0u16; 128];
    let mut fs_buf = [0u16; 64];
    let got_vol = unsafe {
        GetVolumeInformationW(
            PCWSTR(root_z.as_ptr()),
            Some(&mut vol_buf),
            None,
            None,
            None,
            Some(&mut fs_buf),
        )
        .is_ok()
    };
    let (label, fs_name) = if got_vol {
        let vlen = vol_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(vol_buf.len());
        let flen = fs_buf.iter().position(|&c| c == 0).unwrap_or(fs_buf.len());
        (
            String::from_utf16_lossy(&vol_buf[..vlen]),
            String::from_utf16_lossy(&fs_buf[..flen]),
        )
    } else {
        (String::new(), String::new())
    };
    let mut free = 0u64;
    let mut total = 0u64;
    let space = unsafe {
        if GetDiskFreeSpaceExW(
            PCWSTR(root_z.as_ptr()),
            Some(&mut free),
            Some(&mut total),
            None,
        )
        .is_ok()
            && total > 0
        {
            Some((free, total))
        } else {
            None
        }
    };
    (label, fs_name, space)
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
            let is_surrogate = is_reparse && is_name_surrogate_reparse(find.dwReserved0);
            if is_dir {
                if let Ok(mut snap) = shared.lock() {
                    snap.folders += 1;
                }
                if !is_surrogate {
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

fn compute_file_sha256_cancellable(path: &WidePath, cancel: &AtomicBool) -> Result<String, String> {
    struct AlgHandle(BCRYPT_ALG_HANDLE);
    impl Drop for AlgHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = BCryptCloseAlgorithmProvider(self.0, 0);
                }
            }
        }
    }
    struct HashHandle(BCRYPT_HASH_HANDLE);
    impl Drop for HashHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = BCryptDestroyHash(self.0);
                }
            }
        }
    }

    let mut file =
        std::fs::File::open(path.to_os_string()).map_err(|e| format!("Cannot open file: {e}"))?;

    let mut alg_raw = BCRYPT_ALG_HANDLE(null_mut());
    let status = unsafe {
        BCryptOpenAlgorithmProvider(
            &mut alg_raw,
            BCRYPT_SHA256_ALGORITHM,
            None,
            BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0),
        )
    };
    if status.0 < 0 {
        return Err(format!("Crypto provider error ({:#x})", status.0));
    }
    let alg = AlgHandle(alg_raw);

    let mut hash_raw = BCRYPT_HASH_HANDLE(null_mut());
    let status = unsafe { BCryptCreateHash(alg.0, &mut hash_raw, None, None, 0) };
    if status.0 < 0 {
        return Err(format!("Hash init error ({:#x})", status.0));
    }
    let hash = HashHandle(hash_raw);

    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".to_string());
        }
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Read error: {e}"))?;
        if n == 0 {
            break;
        }
        let status = unsafe { BCryptHashData(hash.0, &buf[..n], 0) };
        if status.0 < 0 {
            return Err(format!("Hash error ({:#x})", status.0));
        }
    }

    let mut digest = [0u8; 32];
    let status = unsafe { BCryptFinishHash(hash.0, &mut digest, 0) };
    if status.0 < 0 {
        return Err(format!("Hash finish error ({:#x})", status.0));
    }

    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

fn copy_text_to_clipboard(owner: HWND, text: &str) -> bool {
    crate::shell::clipboard::copy_unicode_text_to_clipboard(owner, text).is_ok()
}

fn checkboxes_dirty(state: &PropsDialogState) -> Option<u32> {
    let controls = state.controls.get();
    if !controls.can_edit_attrs {
        return None;
    }
    let ro_now = !controls.chk_readonly.0.is_null()
        && unsafe { SendMessageW(controls.chk_readonly, BM_GETCHECK_MSG, None, None).0 }
            == BST_CHECKED_VAL;
    let hid_now = !controls.chk_hidden.0.is_null()
        && unsafe { SendMessageW(controls.chk_hidden, BM_GETCHECK_MSG, None, None).0 }
            == BST_CHECKED_VAL;
    let ro_init = (controls.initial_attrs & FILE_ATTRIBUTE_READONLY.0) != 0;
    let hid_init = (controls.initial_attrs & FILE_ATTRIBUTE_HIDDEN.0) != 0;
    if ro_now == ro_init && hid_now == hid_init {
        return None;
    }
    let mut new_attrs = controls.initial_attrs;
    if ro_now {
        new_attrs |= FILE_ATTRIBUTE_READONLY.0;
    } else {
        new_attrs &= !FILE_ATTRIBUTE_READONLY.0;
    }
    if hid_now {
        new_attrs |= FILE_ATTRIBUTE_HIDDEN.0;
    } else {
        new_attrs &= !FILE_ATTRIBUTE_HIDDEN.0;
    }
    Some(new_attrs)
}

fn update_close_btn_label(state: &PropsDialogState) {
    let controls = state.controls.get();
    if controls.close_btn.0.is_null() {
        return;
    }
    let label = if checkboxes_dirty(state).is_some() {
        "Apply && Close"
    } else {
        "Close"
    };
    let w = wide_z(label);
    unsafe {
        let _ = SetWindowTextW(controls.close_btn, PCWSTR(w.as_ptr()));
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
    let controls = state.controls.get();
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
            if ctrl == controls.path_edit
                || (!controls.target_edit.0.is_null() && ctrl == controls.target_edit)
                || (!controls.hash_edit.0.is_null() && ctrl == controls.hash_edit)
            {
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
        WM_APP_PROPS_INFO => {
            let answers = state
                .answers
                .lock()
                .map(|mut a| std::mem::take(&mut *a))
                .unwrap_or_default();
            if let Some(info) = answers.info {
                fill_dialog(hwnd, state, &info);
            }
            if let Some(target) = answers.link_target {
                let text = wide_z(target.as_deref().unwrap_or("Unavailable"));
                let target_edit = state.controls.get().target_edit;
                unsafe {
                    let _ = SetWindowTextW(target_edit, PCWSTR(text.as_ptr()));
                }
            }
            windows::Win32::Foundation::LRESULT(0)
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
                    let _ = SetWindowTextW(controls.size_label, PCWSTR(wz.as_ptr()));
                }
            }
            windows::Win32::Foundation::LRESULT(0)
        }
        WM_APP_PROPS_HASH => {
            let res = state.hash_state.lock().ok().and_then(|mut g| {
                g.running = false;
                g.result.take()
            });
            if let Some(res) = res {
                match res {
                    Ok(hex) => {
                        *state.computed_hash.borrow_mut() = Some(hex.clone());
                        let hw = wide_z(&hex);
                        let bw = wide_z("Copy SHA-256");
                        unsafe {
                            let _ = SetWindowTextW(controls.hash_edit, PCWSTR(hw.as_ptr()));
                            let _ = SetWindowTextW(controls.hash_btn, PCWSTR(bw.as_ptr()));
                            let _ = EnableWindow(controls.hash_btn, true);
                        }
                    }
                    Err(err) => {
                        let ew = wide_z(&format!("Failed: {err}"));
                        let bw = wide_z("SHA-256");
                        unsafe {
                            let _ = SetWindowTextW(controls.hash_edit, PCWSTR(ew.as_ptr()));
                            let _ = SetWindowTextW(controls.hash_btn, PCWSTR(bw.as_ptr()));
                            let _ = EnableWindow(controls.hash_btn, true);
                        }
                    }
                }
            }
            windows::Win32::Foundation::LRESULT(0)
        }
        WM_COMMAND => {
            let id = (w.0 & 0xFFFF) as i32;
            if id == ID_PROPS_CHK_READONLY || id == ID_PROPS_CHK_HIDDEN {
                update_close_btn_label(state);
                return windows::Win32::Foundation::LRESULT(0);
            } else if id == IDOK.0 {
                if let Some(new_attrs) = checkboxes_dirty(state) {
                    let ext = state.target_path.to_extended_wide_z();
                    let res = unsafe {
                        SetFileAttributesW(
                            PCWSTR(ext.as_ptr()),
                            FILE_FLAGS_AND_ATTRIBUTES(new_attrs),
                        )
                    };
                    if let Err(err) = res {
                        let _ = show_message_dialog_palette(
                            hwnd,
                            &state.palette,
                            &MessageDialogOptions {
                                title: "Attributes",
                                heading: None,
                                body: &format!(
                                    "Could not update file attributes:\n{}",
                                    err.message()
                                ),
                                details: None,
                                icon: MessageIcon::Error,
                                buttons: MessageButtons::Ok,
                                default_button: MessageResult::Ok,
                                copy_text: None,
                            },
                        );
                        return windows::Win32::Foundation::LRESULT(0);
                    }
                }
                state.chosen_action.set(PropertiesDialogAction::Closed);
                state.done.set(true);
                return windows::Win32::Foundation::LRESULT(0);
            } else if id == IDCANCEL.0 {
                state.chosen_action.set(PropertiesDialogAction::Closed);
                state.done.set(true);
                return windows::Win32::Foundation::LRESULT(0);
            } else if id == ID_PROPS_COPY_BTN as i32 {
                if copy_text_to_clipboard(hwnd, &state.full_path) {
                    let copied = wide_z("Copied!");
                    unsafe {
                        let _ = SetWindowTextW(controls.copy_btn, PCWSTR(copied.as_ptr()));
                    }
                }
                return windows::Win32::Foundation::LRESULT(0);
            } else if id == ID_PROPS_WINPROPS_BTN as i32 {
                state
                    .chosen_action
                    .set(PropertiesDialogAction::OpenWindowsProperties);
                state.done.set(true);
                return windows::Win32::Foundation::LRESULT(0);
            } else if id == ID_PROPS_COMPANION_BTN as i32 {
                state.chosen_action.set(controls.companion_action);
                state.done.set(true);
                return windows::Win32::Foundation::LRESULT(0);
            } else if id == ID_PROPS_HASH_BTN as i32 {
                if let Some(ref existing) = *state.computed_hash.borrow() {
                    if copy_text_to_clipboard(hwnd, existing) {
                        let copied = wide_z("Hash Copied!");
                        unsafe {
                            let _ = SetWindowTextW(controls.hash_btn, PCWSTR(copied.as_ptr()));
                        }
                    }
                    return windows::Win32::Foundation::LRESULT(0);
                }
                let already_running = state.hash_state.lock().ok().is_some_and(|mut g| {
                    if g.running {
                        true
                    } else {
                        g.running = true;
                        g.result = None;
                        false
                    }
                });
                if !already_running {
                    let calc_w = wide_z("Computing SHA-256…");
                    unsafe {
                        let _ = SetWindowTextW(controls.hash_edit, PCWSTR(calc_w.as_ptr()));
                        let _ = EnableWindow(controls.hash_btn, false);
                    }
                    let path_clone = state.target_path.clone();
                    let cancel_clone = Arc::clone(&state.cancel_workers);
                    let hash_clone = Arc::clone(&state.hash_state);
                    let dlg_raw = hwnd.0 as isize;
                    let _ =
                        thread::Builder::new()
                            .name("lc-props-sha256".into())
                            .spawn(move || {
                                let res =
                                    compute_file_sha256_cancellable(&path_clone, &cancel_clone);
                                if !cancel_clone.load(Ordering::Relaxed) {
                                    if let Ok(mut g) = hash_clone.lock() {
                                        g.result = Some(res);
                                    }
                                    unsafe {
                                        let _ = PostMessageW(
                                            Some(HWND(dlg_raw as *mut _)),
                                            WM_APP_PROPS_HASH,
                                            WPARAM(0),
                                            LPARAM(0),
                                        );
                                    }
                                }
                            });
                }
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
            -height.max(1),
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

/// Reads what the dialog shows. The target of a link is looked up in a step of its own: it may be
/// offline although the link is not.
fn read_props_step(
    path: &WidePath,
    dlg: HWND,
    answers: Arc<Mutex<PropsAnswers>>,
    closed: Arc<AtomicBool>,
) -> ProbeStep {
    let path = path.clone();
    let probed = path.clone();
    let dlg_raw = dlg.0 as isize;
    let deliver = move |fill: &dyn Fn(&mut PropsAnswers)| {
        if closed.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut answers) = answers.lock() {
            fill(&mut answers);
        }
        unsafe {
            let _ = PostMessageW(
                Some(HWND(dlg_raw as *mut _)),
                WM_APP_PROPS_INFO,
                WPARAM(0),
                LPARAM(0),
            );
        }
    };
    ProbeStep::new(&probed, move |_| {
        let info = read_props_info(&path);
        deliver(&|answers| answers.info = Some(info.clone()));
        if !info.is_name_surrogate {
            return None;
        }
        let link = path.clone();
        Some(ProbeStep::through_link(&link, move |_| {
            let target = resolve_reparse_target(&path);
            deliver(&|answers| answers.link_target = Some(target.clone()));
            None
        }))
    })
}

fn read_props_info(path: &WidePath) -> PropsInfo {
    let is_drive = is_drive_root(path);
    let ext = path.to_extended_wide_z();
    let mut data = WIN32_FILE_ATTRIBUTE_DATA::default();
    let has_info = unsafe {
        GetFileAttributesExW(
            PCWSTR(ext.as_ptr()),
            GetFileExInfoStandard,
            &mut data as *mut _ as *mut _,
        )
        .is_ok()
    };
    let is_reparse = has_info && (data.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;
    let (drive_label, drive_fs, drive_space) = if is_drive {
        query_drive_volume_info(path)
    } else {
        Default::default()
    };
    PropsInfo {
        has_info,
        data,
        is_name_surrogate: is_reparse
            && !is_drive
            && is_name_surrogate_reparse(query_reparse_tag(path)),
        drive_label,
        drive_fs,
        drive_space,
    }
}

/// Creates the controls, with placeholders while `info` is `None`, and sizes the window for them.
fn build_controls(dlg: HWND, state: &PropsDialogState, info: Option<&PropsInfo>) {
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
    let path = &state.target_path;
    let palette = &state.palette;
    let loading = info.is_none();
    let (unknown, unavailable) = if loading {
        (LOADING, LOADING)
    } else {
        ("—", "Unavailable")
    };
    let info = info.cloned().unwrap_or_default();
    let has_info = info.has_info;
    let is_name_surrogate = info.is_name_surrogate;
    let is_drive = is_drive_root(path);
    let attrs = if has_info {
        info.data.dwFileAttributes
    } else {
        0
    };
    let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0 || is_drive;
    let file_size = ((info.data.nFileSizeHigh as u64) << 32) | (info.data.nFileSizeLow as u64);
    let (drive_label, drive_fs, drive_space) = (info.drive_label, info.drive_fs, info.drive_space);

    let name = if is_drive && !drive_label.is_empty() {
        format!(
            "{drive_label} ({})",
            path.display_name().trim_end_matches('\\')
        )
    } else {
        path.display_name()
    };
    let location = path
        .parent()
        .map(|p| p.to_string_lossy())
        .unwrap_or_else(|| "This PC".to_string());

    let ext_lower = file_ext_lower(path);
    let type_desc = if loading {
        LOADING.to_string()
    } else if is_drive {
        if drive_fs.is_empty() {
            "Local Disk".to_string()
        } else {
            format!("Local Disk ({drive_fs})")
        }
    } else if is_dir && is_name_surrogate {
        "Directory Junction / SymLink".to_string()
    } else if is_dir {
        "File folder".to_string()
    } else if is_name_surrogate {
        "Symbolic link".to_string()
    } else if ext_lower.is_empty() {
        "File".to_string()
    } else {
        format!("{} File (.{})", ext_lower.to_ascii_uppercase(), ext_lower)
    };

    let (companion_action, companion_label) = if is_drive || loading {
        (PropertiesDialogAction::Closed, None)
    } else if !is_dir && is_lightframe_image_ext(&ext_lower) {
        if state.lightframe_available {
            (
                PropertiesDialogAction::OpenInLightFrame,
                Some("Open in LightFrame"),
            )
        } else {
            (PropertiesDialogAction::Closed, None)
        }
    } else if !is_dir && is_lightpad_candidate_path(path) {
        if state.lightpad_available {
            (
                PropertiesDialogAction::OpenInLightPad,
                Some("Open in LightPad"),
            )
        } else {
            (PropertiesDialogAction::Closed, None)
        }
    } else if is_dir && state.lightframe_available && is_lightframe_folder_allowed(path) {
        (
            PropertiesDialogAction::OpenInLightFrame,
            Some("Open folder in LightFrame"),
        )
    } else {
        (PropertiesDialogAction::Closed, None)
    };

    let dpi = state.dpi;
    let s = |v: i32| ((v * dpi as i32 + 48) / 96).max(1);

    let show_hash_row = !is_dir && has_info;
    let show_target_row = is_name_surrogate;
    let base_h_dip = if is_drive {
        372
    } else {
        412 + if show_target_row { 34 } else { 0 } + if show_hash_row { 36 } else { 0 }
    };
    let placed = center_and_clamp_dialog(state.owner, s(560), s(base_h_dip));
    let title_w = wide_z(&format!("{name} Properties"));
    unsafe {
        let _ = SetWindowTextW(dlg, PCWSTR(title_w.as_ptr()));
        let mut now = RECT::default();
        let _ = GetWindowRect(dlg, &mut now);
        let last = state.placed.replace(placed);
        let moved_by_user = (now.left, now.top) != (last.left, last.top);
        let _ = SetWindowPos(
            dlg,
            None,
            placed.left,
            placed.top,
            placed.right - placed.left,
            placed.bottom - placed.top,
            SWP_NOZORDER
                | SWP_NOACTIVATE
                | if moved_by_user {
                    SWP_NOMOVE
                } else {
                    Default::default()
                },
        );
    }

    let dark = palette.kind == ThemeKind::Dark;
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

    let mut y_cur = s(74);
    let row_step = s(28);
    let mut next_lbl_id = ID_PROPS_LABEL_FIRST;

    // Path edit row (selectable / copyable)
    let path_lbl_txt = wide_z("Full path:");
    let path_val_txt = wide_z(&state.full_path);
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
            Some(HMENU(next_lbl_id as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    next_lbl_id += 1;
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

    let mut target_edit = HWND::default();
    if show_target_row {
        let t_lbl_txt = wide_z("Target:");
        let t_val_txt = wide_z(LOADING);
        let lbl_t = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(cls_static.as_ptr()),
                PCWSTR(t_lbl_txt.as_ptr()),
                WS_CHILD
                    | WS_VISIBLE
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(SS_NOPREFIX_STYLE),
                margin,
                y_cur + s(3),
                label_w,
                s(20),
                Some(dlg),
                Some(HMENU(next_lbl_id as isize as *mut _)),
                Some(instance),
                None,
            )
            .unwrap_or_default()
        };
        next_lbl_id += 1;
        target_edit = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(cls_edit.as_ptr()),
                PCWSTR(t_val_txt.as_ptr()),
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
                Some(HMENU(ID_PROPS_TARGET_EDIT as isize as *mut _)),
                Some(instance),
                None,
            )
            .unwrap_or_default()
        };
        controls_body.push(lbl_t);
        controls_body.push(target_edit);
        y_cur += s(34);
    }

    let mut size_label = HWND::default();
    let mut chk_readonly = HWND::default();
    let mut chk_hidden = HWND::default();
    let mut hash_edit = HWND::default();
    let mut hash_btn = HWND::default();

    if is_drive {
        let cap_str = drive_space
            .map(|(_, t)| format_exact_size(t))
            .unwrap_or_else(|| unavailable.to_string());
        let used_str = drive_space
            .map(|(f, t)| format_exact_size(t.saturating_sub(f)))
            .unwrap_or_else(|| unavailable.to_string());
        let free_str = drive_space
            .map(|(f, _)| format_exact_size(f))
            .unwrap_or_else(|| unavailable.to_string());
        let lbl_display = if drive_label.is_empty() {
            unknown
        } else {
            drive_label.as_str()
        };
        let fs_display = if drive_fs.is_empty() {
            unknown
        } else {
            drive_fs.as_str()
        };
        let rows: [(&str, &str, i32); 5] = [
            ("Volume label:", lbl_display, 1960),
            ("File system:", fs_display, 1961),
            ("Capacity:", &cap_str, 1962),
            ("Used space:", &used_str, 1963),
            ("Free space:", &free_str, 1964),
        ];
        for (lbl, val, val_id) in rows {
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
                    Some(HMENU(next_lbl_id as isize as *mut _)),
                    Some(instance),
                    None,
                )
                .unwrap_or_default()
            };
            next_lbl_id += 1;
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
                    Some(HMENU(val_id as isize as *mut _)),
                    Some(instance),
                    None,
                )
                .unwrap_or_default()
            };
            controls_body.push(lbl_hwnd);
            controls_body.push(val_hwnd);
            y_cur += row_step;
        }
    } else {
        let initial_size_str = if !has_info {
            unavailable.to_string()
        } else if is_dir && is_name_surrogate {
            "Directory junction / symlink (target not traversed)".to_string()
        } else if is_dir {
            "Calculating…".to_string()
        } else {
            format_exact_size(file_size)
        };
        let created_str = if has_info {
            format_filetime_local(info.data.ftCreationTime)
        } else {
            unknown.to_string()
        };
        let modified_str = if has_info {
            format_filetime_local(info.data.ftLastWriteTime)
        } else {
            unknown.to_string()
        };
        let accessed_str = if has_info {
            format_filetime_local(info.data.ftLastAccessTime)
        } else {
            unknown.to_string()
        };

        let rows: [(&str, &str, i32); 5] = [
            ("Location:", &location, 1960),
            ("Size:", &initial_size_str, ID_PROPS_SIZE_VAL),
            ("Created:", &created_str, 1961),
            ("Modified:", &modified_str, 1962),
            ("Accessed:", &accessed_str, 1963),
        ];
        for (lbl, val, val_id) in rows {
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
                    Some(HMENU(next_lbl_id as isize as *mut _)),
                    Some(instance),
                    None,
                )
                .unwrap_or_default()
            };
            next_lbl_id += 1;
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
                    Some(HMENU(val_id as isize as *mut _)),
                    Some(instance),
                    None,
                )
                .unwrap_or_default()
            };
            if val_id == ID_PROPS_SIZE_VAL {
                size_label = val_hwnd;
            }
            controls_body.push(lbl_hwnd);
            controls_body.push(val_hwnd);
            y_cur += row_step;
        }

        // Editable attributes row (Read-only, Hidden + extra read-only flags)
        let attr_lbl_w = wide_z("Attributes:");
        let lbl_attr = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(cls_static.as_ptr()),
                PCWSTR(attr_lbl_w.as_ptr()),
                WS_CHILD
                    | WS_VISIBLE
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(SS_NOPREFIX_STYLE),
                margin,
                y_cur + s(1),
                label_w,
                s(20),
                Some(dlg),
                Some(HMENU(next_lbl_id as isize as *mut _)),
                Some(instance),
                None,
            )
            .unwrap_or_default()
        };
        next_lbl_id += 1;
        controls_body.push(lbl_attr);

        if has_info {
            let ro_w = wide_z("Read-only");
            let hid_w = wide_z("Hidden");
            let ro_w_px = s(96);
            let hid_w_px = s(82);
            chk_readonly = unsafe {
                CreateWindowExW(
                    Default::default(),
                    PCWSTR(cls_button.as_ptr()),
                    PCWSTR(ro_w.as_ptr()),
                    WS_CHILD
                        | WS_VISIBLE
                        | WS_TABSTOP
                        | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                            BS_AUTOCHECKBOX as u32,
                        ),
                    val_x,
                    y_cur,
                    ro_w_px,
                    s(22),
                    Some(dlg),
                    Some(HMENU(ID_PROPS_CHK_READONLY as isize as *mut _)),
                    Some(instance),
                    None,
                )
                .unwrap_or_default()
            };
            chk_hidden = unsafe {
                CreateWindowExW(
                    Default::default(),
                    PCWSTR(cls_button.as_ptr()),
                    PCWSTR(hid_w.as_ptr()),
                    WS_CHILD
                        | WS_VISIBLE
                        | WS_TABSTOP
                        | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                            BS_AUTOCHECKBOX as u32,
                        ),
                    val_x + ro_w_px + s(8),
                    y_cur,
                    hid_w_px,
                    s(22),
                    Some(dlg),
                    Some(HMENU(ID_PROPS_CHK_HIDDEN as isize as *mut _)),
                    Some(instance),
                    None,
                )
                .unwrap_or_default()
            };
            controls_body.push(chk_readonly);
            controls_body.push(chk_hidden);

            let extra = format_extra_attributes(attrs, is_name_surrogate);
            if !extra.is_empty() {
                let extra_x = val_x + ro_w_px + hid_w_px + s(16);
                let extra_w = (cw - margin - extra_x).max(s(40));
                let ew = wide_z(&extra);
                let extra_lbl = unsafe {
                    CreateWindowExW(
                        Default::default(),
                        PCWSTR(cls_static.as_ptr()),
                        PCWSTR(ew.as_ptr()),
                        WS_CHILD
                            | WS_VISIBLE
                            | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                                SS_NOPREFIX_STYLE,
                            ),
                        extra_x,
                        y_cur + s(1),
                        extra_w,
                        s(20),
                        Some(dlg),
                        Some(HMENU(next_lbl_id as isize as *mut _)),
                        Some(instance),
                        None,
                    )
                    .unwrap_or_default()
                };
                next_lbl_id += 1;
                controls_body.push(extra_lbl);
            }
        }
        y_cur += s(30);

        if show_hash_row {
            let h_lbl_w = wide_z("SHA-256:");
            let h_lbl = unsafe {
                CreateWindowExW(
                    Default::default(),
                    PCWSTR(cls_static.as_ptr()),
                    PCWSTR(h_lbl_w.as_ptr()),
                    WS_CHILD
                        | WS_VISIBLE
                        | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(SS_NOPREFIX_STYLE),
                    margin,
                    y_cur + s(3),
                    label_w,
                    s(20),
                    Some(dlg),
                    Some(HMENU(next_lbl_id as isize as *mut _)),
                    Some(instance),
                    None,
                )
                .unwrap_or_default()
            };
            let h_btn_w = s(106);
            let h_edit_w = (val_w - h_btn_w - s(8)).max(s(80));
            let h_placeholder = wide_z("On demand — click Compute");
            hash_edit = unsafe {
                CreateWindowExW(
                    Default::default(),
                    PCWSTR(cls_edit.as_ptr()),
                    PCWSTR(h_placeholder.as_ptr()),
                    WS_CHILD
                        | WS_VISIBLE
                        | WS_TABSTOP
                        | WS_BORDER
                        | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                            (ES_AUTOHSCROLL | ES_READONLY) as u32,
                        ),
                    val_x,
                    y_cur,
                    h_edit_w,
                    s(24),
                    Some(dlg),
                    Some(HMENU(ID_PROPS_HASH_EDIT as isize as *mut _)),
                    Some(instance),
                    None,
                )
                .unwrap_or_default()
            };
            let h_btn_txt = wide_z("Compute");
            hash_btn = unsafe {
                CreateWindowExW(
                    Default::default(),
                    PCWSTR(cls_button.as_ptr()),
                    PCWSTR(h_btn_txt.as_ptr()),
                    WS_CHILD
                        | WS_VISIBLE
                        | WS_TABSTOP
                        | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                            BS_PUSHBUTTON as u32,
                        ),
                    val_x + h_edit_w + s(8),
                    y_cur,
                    h_btn_w,
                    s(24),
                    Some(dlg),
                    Some(HMENU(ID_PROPS_HASH_BTN as usize as *mut _)),
                    Some(instance),
                    None,
                )
                .unwrap_or_default()
            };
            controls_body.push(h_lbl);
            controls_body.push(hash_edit);
            controls_body.push(hash_btn);
        }
    }

    let btn_y = ch - s(42);
    let btn_h = s(28);
    let copy_w = s(86);
    let win_props_w = s(136);
    let close_w = s(106);
    let close_x = cw - margin - close_w;

    let txt_copy = wide_z("Copy Path");
    let txt_winprops = wide_z("Windows Properties…");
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

    let winprops_btn = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_button.as_ptr()),
            PCWSTR(txt_winprops.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_PUSHBUTTON as u32),
            margin + copy_w + s(6),
            btn_y,
            win_props_w,
            btn_h,
            Some(dlg),
            Some(HMENU(ID_PROPS_WINPROPS_BTN as usize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    controls_body.push(winprops_btn);

    if let Some(comp_txt) = companion_label {
        let comp_x = margin + copy_w + s(6) + win_props_w + s(6);
        let comp_w = (close_x - s(8) - comp_x).min(s(176));
        if comp_w >= s(88) {
            let txt_comp = wide_z(comp_txt);
            let comp_btn = unsafe {
                CreateWindowExW(
                    Default::default(),
                    PCWSTR(cls_button.as_ptr()),
                    PCWSTR(txt_comp.as_ptr()),
                    WS_CHILD
                        | WS_VISIBLE
                        | WS_TABSTOP
                        | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                            BS_PUSHBUTTON as u32,
                        ),
                    comp_x,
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
                Some(WPARAM(state.title_font.0 as usize)),
                Some(LPARAM(0)),
            );
        }
        for ctrl in controls_body {
            if !ctrl.0.is_null() {
                let _ = SendMessageW(
                    ctrl,
                    WM_SETFONT,
                    Some(WPARAM(state.body_font.0 as usize)),
                    Some(LPARAM(0)),
                );
                if palette.kind != ThemeKind::HighContrast {
                    apply_control_theme(ctrl, dark);
                }
            }
        }
        if !chk_readonly.0.is_null() {
            let _ = SendMessageW(
                chk_readonly,
                BM_SETCHECK_MSG,
                Some(WPARAM(if (attrs & FILE_ATTRIBUTE_READONLY.0) != 0 {
                    BST_CHECKED_VAL as usize
                } else {
                    BST_UNCHECKED_VAL as usize
                })),
                Some(LPARAM(0)),
            );
        }
        if !chk_hidden.0.is_null() {
            let _ = SendMessageW(
                chk_hidden,
                BM_SETCHECK_MSG,
                Some(WPARAM(if (attrs & FILE_ATTRIBUTE_HIDDEN.0) != 0 {
                    BST_CHECKED_VAL as usize
                } else {
                    BST_UNCHECKED_VAL as usize
                })),
                Some(LPARAM(0)),
            );
        }
    }
    state.controls.set(PropsControls {
        path_edit,
        target_edit,
        hash_edit,
        size_label,
        copy_btn,
        hash_btn,
        close_btn,
        chk_readonly,
        chk_hidden,
        initial_attrs: attrs,
        can_edit_attrs: !is_drive && has_info,
        companion_action,
    });
}

/// Replaces the placeholders by what was read.
fn fill_dialog(dlg: HWND, state: &PropsDialogState, info: &PropsInfo) {
    let visible = unsafe { IsWindowVisible(dlg) }.as_bool();
    unsafe {
        let focused = GetFocus();
        let had_focus = IsChild(dlg, focused).as_bool();
        let focused_id = GetDlgCtrlID(focused);
        if visible {
            let _ = SendMessageW(dlg, WM_SETREDRAW, Some(WPARAM(0)), None);
        }
        while let Ok(child) = GetWindow(dlg, GW_CHILD) {
            if DestroyWindow(child).is_err() {
                break;
            }
        }
        build_controls(dlg, state, Some(info));
        if visible {
            let _ = SendMessageW(dlg, WM_SETREDRAW, Some(WPARAM(1)), None);
            let _ = RedrawWindow(
                Some(dlg),
                None,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN,
            );
        }
        if had_focus {
            let same = GetDlgItem(Some(dlg), focused_id).unwrap_or(state.controls.get().close_btn);
            let _ = SetFocus(Some(same));
        }
    }

    let is_dir = (info.data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
    // Only measure ordinary non-drive, non-surrogate directories (never walk drive roots).
    if info.has_info && is_dir && !info.is_name_surrogate && !is_drive_root(&state.target_path) {
        start_dir_size(dlg, state);
    }
}

fn start_dir_size(dlg: HWND, state: &PropsDialogState) {
    let dir_clone = state.target_path.clone();
    let cancel_clone = Arc::clone(&state.cancel_workers);
    let size_clone = Arc::clone(&state.dir_size);
    let dlg_raw = dlg.0 as isize;
    let _ = thread::Builder::new()
        .name("lc-props-size".into())
        .spawn(move || {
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
        });
}

struct PropsDialog {
    dlg: HWND,
    state: Box<PropsDialogState>,
    probes: Arc<PathProbes>,
}

impl PropsDialog {
    /// Creates the dialog, still hidden, and starts to read what it shows.
    fn open(
        owner: HWND,
        path: &WidePath,
        palette: &Palette,
        lightpad_available: bool,
        lightframe_available: bool,
        probes: &Arc<PathProbes>,
    ) -> Option<Self> {
        static REGISTER: Once = Once::new();
        let instance: HINSTANCE =
            unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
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

        let dpi = if !owner.0.is_null() {
            let d = unsafe { GetDpiForWindow(owner) };
            if d > 0 { d } else { 96 }
        } else {
            96
        };
        let text_scale = read_text_scale_factor();
        let font_px = |dip: i32| {
            let px = ((dip * dpi as i32 + 48) / 96).max(1);
            ((px * text_scale as i32 + 50) / 100).max(1)
        };
        let dlg = unsafe {
            CreateWindowExW(
                WS_EX_DLGMODALFRAME,
                PCWSTR(class_name.as_ptr()),
                PCWSTR::null(),
                WS_POPUP | WS_CAPTION | WS_SYSMENU,
                0,
                0,
                0,
                0,
                Some(owner),
                None,
                Some(instance),
                None,
            )
        }
        .ok()?;
        let mut created = RECT::default();
        unsafe {
            let _ = GetWindowRect(dlg, &mut created);
        }
        let state = Box::new(PropsDialogState {
            owner,
            palette: *palette,
            paper_brush: unsafe { CreateSolidBrush(palette.page) },
            input_brush: unsafe { CreateSolidBrush(palette.input_bg) },
            title_font: create_dialog_font("Segoe UI", font_px(17), 600),
            body_font: create_dialog_font("Segoe UI", font_px(13), 400),
            dpi,
            lightpad_available,
            lightframe_available,
            placed: Cell::new(created),
            controls: Cell::default(),
            target_path: path.clone(),
            full_path: path.to_string_lossy(),
            answers: Arc::default(),
            dir_size: Arc::default(),
            hash_state: Arc::default(),
            cancel_workers: Arc::default(),
            computed_hash: RefCell::new(None),
            done: Cell::new(false),
            chosen_action: Cell::new(PropertiesDialogAction::Closed),
        });
        apply_immersive_dark_titlebar(dlg, palette);
        build_controls(dlg, &state, None);
        unsafe {
            SetWindowLongPtrW(
                dlg,
                GWLP_USERDATA,
                &*state as *const PropsDialogState as isize,
            );
        }
        let step = read_props_step(
            path,
            dlg,
            Arc::clone(&state.answers),
            Arc::clone(&state.cancel_workers),
        );
        probes.request(ProbeKey::Properties, step);
        Some(Self {
            dlg,
            state,
            probes: Arc::clone(probes),
        })
    }
}

impl Drop for PropsDialog {
    fn drop(&mut self) {
        // Signal cancel and detach background threads — never block the UI thread with join()!
        self.state.cancel_workers.store(true, Ordering::Release);
        self.probes.cancel(ProbeKey::Properties);
        unsafe {
            SetWindowLongPtrW(self.dlg, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.dlg);
            for obj in [
                HGDIOBJ(self.state.paper_brush.0),
                HGDIOBJ(self.state.input_brush.0),
                HGDIOBJ(self.state.title_font.0),
                HGDIOBJ(self.state.body_font.0),
            ] {
                if !obj.0.is_null() {
                    let _ = DeleteObject(obj);
                }
            }
        }
    }
}

pub fn show_properties_dialog(
    owner: HWND,
    path: &WidePath,
    palette: &Palette,
    lightpad_available: bool,
    lightframe_available: bool,
    probes: &Arc<PathProbes>,
) -> PropertiesDialogAction {
    let Some(dialog) = PropsDialog::open(
        owner,
        path,
        palette,
        lightpad_available,
        lightframe_available,
        probes,
    ) else {
        return PropertiesDialogAction::Closed;
    };
    let (dlg, state) = (dialog.dlg, &dialog.state);

    let was_enabled = !owner.0.is_null() && unsafe { IsWindowEnabled(owner).as_bool() };
    if !owner.0.is_null() {
        unsafe {
            let _ = EnableWindow(owner, false);
        }
    }
    unsafe {
        let _ = ShowWindow(dlg, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(dlg);
        let close_btn = state.controls.get().close_btn;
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

    let chosen = state.chosen_action.get();
    if was_enabled {
        unsafe {
            let _ = EnableWindow(owner, true);
        }
    }
    drop(dialog);
    unsafe {
        if !owner.0.is_null() && IsWindow(Some(owner)).as_bool() {
            let _ = SetForegroundWindow(owner);
        }
    }
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::hold_lookups;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowTextW, PM_REMOVE, PeekMessageW};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lc-props-{tag}-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn open(path: &Path, probes: &Arc<PathProbes>) -> PropsDialog {
        let path = WidePath::from_os_str(path.as_os_str());
        PropsDialog::open(
            HWND::default(),
            &path,
            &Palette::light(),
            true,
            true,
            probes,
        )
        .unwrap()
    }

    fn text(dialog: &PropsDialog, id: i32) -> Option<String> {
        let ctrl = unsafe { GetDlgItem(Some(dialog.dlg), id) }.ok()?;
        let mut buf = [0u16; 512];
        let len = unsafe { GetWindowTextW(ctrl, &mut buf) } as usize;
        Some(String::from_utf16_lossy(&buf[..len]))
    }

    fn pump_until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            let mut msg = MSG::default();
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&msg) };
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn height(dialog: &PropsDialog) -> i32 {
        let mut rc = RECT::default();
        unsafe { GetWindowRect(dialog.dlg, &mut rc) }.unwrap();
        rc.bottom - rc.top
    }

    #[test]
    fn opens_with_placeholders_and_fills_them_in_when_the_disk_answers() {
        let dir = temp_dir("fill");
        let file = dir.join("note.txt");
        std::fs::write(&file, b"hello").unwrap();
        let probes = Arc::new(PathProbes::default());

        let held = hold_lookups(&probes, &WidePath::from_os_str(file.as_os_str()));
        let dialog = open(&file, &probes);
        let small = height(&dialog);
        assert_eq!(text(&dialog, ID_PROPS_SIZE_VAL).as_deref(), Some(LOADING));
        assert_eq!(text(&dialog, ID_PROPS_SUBTITLE).as_deref(), Some(LOADING));
        assert_eq!(text(&dialog, ID_PROPS_HASH_BTN as i32), None);
        assert_eq!(text(&dialog, ID_PROPS_CHK_READONLY), None);
        assert_eq!(checkboxes_dirty(&dialog.state), None);
        assert_eq!(text(&dialog, IDOK.0).as_deref(), Some("Close"));

        drop(held);
        pump_until("the size", || {
            text(&dialog, ID_PROPS_SIZE_VAL).as_deref() == Some("5 bytes")
        });
        assert_eq!(
            text(&dialog, ID_PROPS_SUBTITLE).as_deref(),
            Some("TXT File (.txt)")
        );
        assert!(text(&dialog, ID_PROPS_HASH_BTN as i32).is_some());
        assert!(text(&dialog, ID_PROPS_CHK_READONLY).is_some());
        assert!(text(&dialog, ID_PROPS_COMPANION_BTN as i32).is_some());
        assert!(height(&dialog) > small);
        drop(dialog);

        let dialog = open(&dir, &probes);
        pump_until("the folder size", || {
            text(&dialog, ID_PROPS_SIZE_VAL).is_some_and(|t| t.contains("1 files"))
        });
        assert_eq!(height(&dialog), small);
        drop(dialog);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_answer_for_a_closed_dialog_does_not_reach_the_next_one() {
        let dir = temp_dir("late");
        let probes = Arc::new(PathProbes::default());
        let held = hold_lookups(&probes, &WidePath::from_os_str(dir.as_os_str()));
        let closed = open(&dir, &probes);
        let answers = Arc::clone(&closed.state.answers);
        drop(closed);
        let missing = open(&dir.join("missing.txt"), &probes);
        drop(held);
        pump_until("the second answer", || {
            text(&missing, ID_PROPS_SIZE_VAL).as_deref() == Some("Unavailable")
        });
        assert!(answers.lock().unwrap().info.is_none());
        drop(missing);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_link_shows_at_once_and_its_target_when_that_is_known() {
        let dir = temp_dir("link");
        let target = dir.join("target");
        let link = dir.join("link");
        std::fs::create_dir(&target).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &target])
            .output()
            .unwrap();
        assert!(made.status.success());

        let dialog = open(&link, &Arc::new(PathProbes::default()));
        pump_until("the target", || {
            text(&dialog, ID_PROPS_TARGET_EDIT)
                .is_some_and(|t| t.to_lowercase().ends_with("\\target"))
        });
        let size = text(&dialog, ID_PROPS_SIZE_VAL).unwrap();
        assert!(size.contains("not traversed"), "{size}");
        drop(dialog);
        std::fs::remove_dir(&link).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
