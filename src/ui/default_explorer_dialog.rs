use crate::settings::center_and_clamp_dialog;
use crate::shell::default_explorer::{
    DefaultExplorerOptions, DefaultExplorerStatus, inspect_default_explorer_status,
    register_default_explorer, restore_default_explorer,
};
use crate::ui::message_dialog::{
    MessageButtons, MessageDialogOptions, MessageIcon, MessageResult, show_message_dialog_palette,
};
use crate::ui::theme::{
    Palette, ThemeKind, apply_control_theme, apply_immersive_dark_titlebar, load_app_icon,
    read_text_scale_factor,
};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::Once;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CreateFontW, CreateSolidBrush, DeleteObject, FONT_CHARSET,
    FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FillRect, HBRUSH, HDC, HFONT, HGDIOBJ, SetBkColor,
    SetTextColor,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CreateWindowExW, DefWindowProcW,
    DestroyWindow, DispatchMessageW, ES_AUTOHSCROLL, ES_READONLY, GWLP_USERDATA, GetClientRect,
    GetDlgCtrlID, GetMessageW, GetWindowLongPtrW, HMENU, IDC_ARROW, IDCANCEL, IsDialogMessageW,
    IsWindow, LoadCursorW, MSG, PostQuitMessage, RegisterClassExW, SW_SHOWNORMAL, SendMessageW,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowTextW, ShowWindow, TranslateMessage, WM_CLOSE,
    WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_ERASEBKGND, WM_SETFONT,
    WNDCLASSEXW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_DLGMODALFRAME, WS_POPUP, WS_SYSMENU,
    WS_TABSTOP, WS_VISIBLE,
};
use windows::core::PCWSTR;

const ID_DEFEXP_TITLE: i32 = 2901;
const ID_DEFEXP_SUBTITLE: i32 = 2902;
const ID_DEFEXP_STATUS: i32 = 2903;
const ID_DEFEXP_PATH_EDIT: i32 = 2904;
const ID_DEFEXP_NOTE: i32 = 2905;
const ID_DEFEXP_CHK_WINE: i32 = 2910;
const ID_DEFEXP_CHK_TABS: i32 = 2911;
const ID_DEFEXP_RESTORE: i32 = 2920;
const ID_DEFEXP_APPLY: i32 = 2921;

const BM_GETCHECK_MSG: u32 = 0x00F0;
const BM_SETCHECK_MSG: u32 = 0x00F1;
const BST_CHECKED_VAL: isize = 1;
const BST_UNCHECKED_VAL: isize = 0;
const EM_SETMARGINS_MSG: u32 = 0x00D3;
const EC_LEFTMARGIN: u32 = 0x0001;
const EC_RIGHTMARGIN: u32 = 0x0002;
const SS_NOPREFIX_STYLE: u32 = 0x0080;

pub struct DefaultExplorerDialogResult {
    pub open_external_in_existing_window: bool,
    pub status_notice: Option<String>,
}

struct DefaultExplorerDlgState {
    palette: Palette,
    paper_brush: HBRUSH,
    input_brush: HBRUSH,
    current_exe: Option<PathBuf>,
    status_lbl: HWND,
    path_edit: HWND,
    chk_win_e: HWND,
    chk_tabs: HWND,
    restore_btn: HWND,
    apply_btn: HWND,
    done: Cell<bool>,
    open_in_tabs: Cell<bool>,
    status_notice: RefCell<Option<String>>,
}

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn set_ctrl_text(hwnd: HWND, text: &str) {
    if !hwnd.0.is_null() {
        let w = wide_z(text);
        unsafe {
            let _ = SetWindowTextW(hwnd, PCWSTR(w.as_ptr()));
        }
    }
}

fn format_status_lines(status: &DefaultExplorerStatus) -> (String, String) {
    let mut parts = Vec::new();
    if status.directory_registered {
        parts.push("Folders");
    }
    if status.drive_registered {
        parts.push("Drives");
    }
    if status.win_e_registered {
        if status.win_e_unverified {
            parts.push("Win+E (unverified)");
        } else {
            parts.push("Win+E");
        }
    }

    let summary = if status.is_fully_registered() {
        let base = format!("Status: Active ({})", parts.join(", "));
        if !status.registered_exe_exists {
            format!("{base} — registered executable is missing; click Update to fix")
        } else if !status.registered_exe_matches_current {
            format!("{base} — points to a different LightCommander binary")
        } else if status.backup_present {
            format!("{base} · Rollback snapshot saved")
        } else {
            base
        }
    } else if status.has_any_registration() {
        format!(
            "Status: Partially registered ({}) — click Set as Default or Restore",
            parts.join(", ")
        )
    } else if status.backup_present {
        "Status: Windows File Explorer (default) · Previous backup snapshot present".to_string()
    } else {
        "Status: Windows File Explorer (default)".to_string()
    };

    let path_text = status
        .registered_exe
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Windows File Explorer (default)".to_string());

    (summary, path_text)
}

fn refresh_dialog_status(st: &DefaultExplorerDlgState) {
    let status = st
        .current_exe
        .as_deref()
        .map(inspect_default_explorer_status)
        .unwrap_or_default();
    let (summary, path_text) = format_status_lines(&status);
    set_ctrl_text(st.status_lbl, &summary);
    set_ctrl_text(st.path_edit, &path_text);

    let apply_label = if status.is_fully_registered() {
        "Update Registration"
    } else {
        "Set as Default"
    };
    set_ctrl_text(st.apply_btn, apply_label);

    if !st.restore_btn.0.is_null() {
        unsafe {
            let _ = EnableWindow(st.restore_btn, status.can_restore());
        }
    }
    if !st.apply_btn.0.is_null() {
        unsafe {
            let _ = EnableWindow(st.apply_btn, st.current_exe.is_some());
        }
    }
}

fn show_modal_error(owner: HWND, palette: &Palette, title: &str, msg: &str) {
    let _ = show_message_dialog_palette(
        owner,
        palette,
        &MessageDialogOptions {
            title,
            heading: None,
            body: msg,
            details: None,
            icon: MessageIcon::Error,
            buttons: MessageButtons::Ok,
            default_button: MessageResult::Ok,
            copy_text: None,
        },
    );
}

unsafe extern "system" fn default_explorer_dlg_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const DefaultExplorerDlgState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, w, l) };
    }
    let st = unsafe { &*ptr };
    match msg {
        WM_ERASEBKGND => {
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut rc);
                FillRect(HDC(w.0 as *mut _), &rc, st.paper_brush);
            }
            windows::Win32::Foundation::LRESULT(1)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
            let hdc = HDC(w.0 as *mut _);
            let ctrl = HWND(l.0 as *mut _);
            if ctrl == st.path_edit {
                unsafe {
                    SetTextColor(hdc, st.palette.text);
                    SetBkColor(hdc, st.palette.input_bg);
                }
                windows::Win32::Foundation::LRESULT(st.input_brush.0 as isize)
            } else {
                let id = unsafe { GetDlgCtrlID(ctrl) };
                let color = if id == ID_DEFEXP_SUBTITLE || id == ID_DEFEXP_NOTE {
                    st.palette.secondary
                } else {
                    st.palette.text
                };
                unsafe {
                    SetTextColor(hdc, color);
                    SetBkColor(hdc, st.palette.page);
                }
                windows::Win32::Foundation::LRESULT(st.paper_brush.0 as isize)
            }
        }
        WM_CTLCOLORBTN => {
            unsafe {
                SetBkColor(HDC(w.0 as *mut _), st.palette.page);
            }
            windows::Win32::Foundation::LRESULT(st.paper_brush.0 as isize)
        }
        WM_COMMAND => {
            let id = (w.0 & 0xFFFF) as i32;
            if id == ID_DEFEXP_APPLY {
                let include_win_e = unsafe {
                    SendMessageW(st.chk_win_e, BM_GETCHECK_MSG, None, None).0 == BST_CHECKED_VAL
                };
                if let Some(ref exe) = st.current_exe {
                    match register_default_explorer(exe, DefaultExplorerOptions { include_win_e }) {
                        Ok(_) => {
                            *st.status_notice.borrow_mut() = Some(if include_win_e {
                                "LightCommander set as default file explorer (including Win+E)."
                                    .to_string()
                            } else {
                                "LightCommander set as default file explorer for folders and drives."
                                    .to_string()
                            });
                            refresh_dialog_status(st);
                        }
                        Err(err) => {
                            show_modal_error(hwnd, &st.palette, "Default File Explorer", &err);
                        }
                    }
                }
                return windows::Win32::Foundation::LRESULT(0);
            } else if id == ID_DEFEXP_RESTORE {
                match restore_default_explorer(false) {
                    Ok(_) => {
                        *st.status_notice.borrow_mut() =
                            Some("Restored Windows File Explorer as default.".to_string());
                        refresh_dialog_status(st);
                    }
                    Err(err) => {
                        show_modal_error(hwnd, &st.palette, "Restore Windows File Explorer", &err);
                    }
                }
                return windows::Win32::Foundation::LRESULT(0);
            } else if id == IDCANCEL.0 {
                let open_tabs = unsafe {
                    SendMessageW(st.chk_tabs, BM_GETCHECK_MSG, None, None).0 == BST_CHECKED_VAL
                };
                st.open_in_tabs.set(open_tabs);
                st.done.set(true);
                return windows::Win32::Foundation::LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, w, l) }
        }
        WM_CLOSE => {
            let open_tabs = unsafe {
                SendMessageW(st.chk_tabs, BM_GETCHECK_MSG, None, None).0 == BST_CHECKED_VAL
            };
            st.open_in_tabs.set(open_tabs);
            st.done.set(true);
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

pub fn show_default_explorer_dialog(
    owner: HWND,
    palette: &Palette,
    current_open_in_tab: bool,
) -> DefaultExplorerDialogResult {
    static REGISTER: Once = Once::new();
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
    let class_name = wide_z("LightCommanderDefaultExplorerDialog");
    REGISTER.call_once(|| {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(default_explorer_dlg_proc),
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
    let s = |v: i32| ((v * dpi as i32 + 48) / 96).max(1);
    let sf = |v: i32| ((s(v) * text_scale as i32 + 50) / 100).max(1);
    let win_w = s(560);
    let win_h = s(370);

    let placed = center_and_clamp_dialog(owner, win_w, win_h);
    let x = placed.left;
    let y = placed.top;
    let cw_win = placed.right - placed.left;
    let ch_win = placed.bottom - placed.top;

    let title_w = wide_z("Default File Explorer");
    let dlg = unsafe {
        CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            WS_POPUP | WS_CAPTION | WS_SYSMENU,
            x,
            y,
            cw_win,
            ch_win,
            Some(owner),
            None,
            Some(instance),
            None,
        )
    };
    let Ok(dlg) = dlg else {
        return DefaultExplorerDialogResult {
            open_external_in_existing_window: current_open_in_tab,
            status_notice: None,
        };
    };

    let dark = palette.kind == ThemeKind::Dark;
    let paper_brush = unsafe { CreateSolidBrush(palette.page) };
    let input_brush = unsafe { CreateSolidBrush(palette.input_bg) };
    let title_font = create_dialog_font("Segoe UI", sf(18), 600);
    let body_font = create_dialog_font("Segoe UI", sf(13), 400);

    apply_immersive_dark_titlebar(dlg, palette);

    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(dlg, &mut client);
    }
    let cw = client.right - client.left;
    let ch = client.bottom - client.top;
    let margin = s(18);
    let inner_w = (cw - margin * 2).max(1);

    let cls_static = wide_z("STATIC");
    let cls_edit = wide_z("EDIT");
    let cls_button = wide_z("BUTTON");
    let noprefix = windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(SS_NOPREFIX_STYLE);

    let title_text = wide_z("Default File Explorer");
    let subtitle_text =
        wide_z("Use LightCommander when opening folders, drives, and the Win+E shortcut.");
    let note_text = wide_z(
        "Applies per-user (HKCU) without admin rights. If Windows 11 ignores the Win+E registry hook, map Win+E directly to LightCommander.exe --shell-open in PowerToys Keyboard Manager. Roll back anytime here or via scripts\\restore-default-explorer.ps1.",
    );

    let title_lbl = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_static.as_ptr()),
            PCWSTR(title_text.as_ptr()),
            WS_CHILD | WS_VISIBLE | noprefix,
            margin,
            s(14),
            inner_w,
            s(24),
            Some(dlg),
            Some(HMENU(ID_DEFEXP_TITLE as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    let subtitle_lbl = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_static.as_ptr()),
            PCWSTR(subtitle_text.as_ptr()),
            WS_CHILD | WS_VISIBLE | noprefix,
            margin,
            s(40),
            inner_w,
            s(20),
            Some(dlg),
            Some(HMENU(ID_DEFEXP_SUBTITLE as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    let empty_w = wide_z("");
    let status_lbl = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_static.as_ptr()),
            PCWSTR(empty_w.as_ptr()),
            WS_CHILD | WS_VISIBLE | noprefix,
            margin,
            s(72),
            inner_w,
            s(20),
            Some(dlg),
            Some(HMENU(ID_DEFEXP_STATUS as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    let path_edit = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_edit.as_ptr()),
            PCWSTR(empty_w.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | WS_BORDER
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                    (ES_AUTOHSCROLL | ES_READONLY) as u32,
                ),
            margin,
            s(96),
            inner_w,
            s(24),
            Some(dlg),
            Some(HMENU(ID_DEFEXP_PATH_EDIT as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };

    let chk_win_e_txt = wide_z("Handle Win+E shortcut (File Explorer key)");
    let chk_win_e = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_button.as_ptr()),
            PCWSTR(chk_win_e_txt.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
            margin,
            s(134),
            inner_w,
            s(22),
            Some(dlg),
            Some(HMENU(ID_DEFEXP_CHK_WINE as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    let chk_tabs_txt = wide_z("Open external folders as a new tab in an existing window");
    let chk_tabs = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_button.as_ptr()),
            PCWSTR(chk_tabs_txt.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
            margin,
            s(162),
            inner_w,
            s(22),
            Some(dlg),
            Some(HMENU(ID_DEFEXP_CHK_TABS as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };

    let note_lbl = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_static.as_ptr()),
            PCWSTR(note_text.as_ptr()),
            WS_CHILD | WS_VISIBLE | noprefix,
            margin,
            s(198),
            inner_w,
            s(58),
            Some(dlg),
            Some(HMENU(ID_DEFEXP_NOTE as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };

    let btn_y = ch - s(42);
    let btn_h = s(28);
    let restore_w = s(188);
    let close_w = s(84);
    let apply_w = s(156);
    let gap = s(8);
    let apply_x = cw - margin - apply_w;
    let close_x = apply_x - gap - close_w;

    let txt_restore = wide_z("Restore Windows Explorer");
    let txt_close = wide_z("Close");
    let txt_apply = wide_z("Set as Default");

    let restore_btn = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_button.as_ptr()),
            PCWSTR(txt_restore.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_PUSHBUTTON as u32),
            margin,
            btn_y,
            restore_w,
            btn_h,
            Some(dlg),
            Some(HMENU(ID_DEFEXP_RESTORE as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    let close_btn = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_button.as_ptr()),
            PCWSTR(txt_close.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_PUSHBUTTON as u32),
            close_x,
            btn_y,
            close_w,
            btn_h,
            Some(dlg),
            Some(HMENU(IDCANCEL.0 as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    let apply_btn = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_button.as_ptr()),
            PCWSTR(txt_apply.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
            apply_x,
            btn_y,
            apply_w,
            btn_h,
            Some(dlg),
            Some(HMENU(ID_DEFEXP_APPLY as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };

    unsafe {
        if !title_lbl.0.is_null() {
            let _ = SendMessageW(
                title_lbl,
                WM_SETFONT,
                Some(WPARAM(title_font.0 as usize)),
                Some(LPARAM(0)),
            );
        }
        for ctrl in [
            subtitle_lbl,
            status_lbl,
            path_edit,
            chk_win_e,
            chk_tabs,
            note_lbl,
            restore_btn,
            close_btn,
            apply_btn,
        ] {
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
        if !path_edit.0.is_null() {
            let h_pad = (s(6) & 0xFFFF) as isize;
            let _ = SendMessageW(
                path_edit,
                EM_SETMARGINS_MSG,
                Some(WPARAM((EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize)),
                Some(LPARAM((h_pad << 16) | h_pad)),
            );
        }
    }

    let current_exe = std::env::current_exe().ok();
    let initial_status = current_exe
        .as_deref()
        .map(inspect_default_explorer_status)
        .unwrap_or_default();
    let initial_win_e = if initial_status.has_any_registration() {
        initial_status.win_e_registered
    } else {
        true
    };
    unsafe {
        if !chk_win_e.0.is_null() {
            let _ = SendMessageW(
                chk_win_e,
                BM_SETCHECK_MSG,
                Some(WPARAM(if initial_win_e {
                    BST_CHECKED_VAL as usize
                } else {
                    BST_UNCHECKED_VAL as usize
                })),
                Some(LPARAM(0)),
            );
        }
        if !chk_tabs.0.is_null() {
            let _ = SendMessageW(
                chk_tabs,
                BM_SETCHECK_MSG,
                Some(WPARAM(if current_open_in_tab {
                    BST_CHECKED_VAL as usize
                } else {
                    BST_UNCHECKED_VAL as usize
                })),
                Some(LPARAM(0)),
            );
        }
    }

    let state = DefaultExplorerDlgState {
        palette: *palette,
        paper_brush,
        input_brush,
        current_exe,
        status_lbl,
        path_edit,
        chk_win_e,
        chk_tabs,
        restore_btn,
        apply_btn,
        done: Cell::new(false),
        open_in_tabs: Cell::new(current_open_in_tab),
        status_notice: RefCell::new(None),
    };
    refresh_dialog_status(&state);

    unsafe {
        SetWindowLongPtrW(
            dlg,
            GWLP_USERDATA,
            &state as *const DefaultExplorerDlgState as isize,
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
        if !apply_btn.0.is_null() {
            let _ = SetFocus(Some(apply_btn));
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

    let result = DefaultExplorerDialogResult {
        open_external_in_existing_window: state.open_in_tabs.get(),
        status_notice: state.status_notice.into_inner(),
    };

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
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_status_lines_labels_win_e_registry_hook_as_unverified() {
        let status = DefaultExplorerStatus {
            directory_registered: true,
            drive_registered: true,
            win_e_registered: true,
            win_e_unverified: true,
            registered_exe: Some(PathBuf::from(r"C:\Apps\LightCommander.exe")),
            registered_exe_matches_current: true,
            registered_exe_exists: true,
            backup_present: true,
        };
        let (summary, path) = format_status_lines(&status);
        assert!(summary.contains("Folders"));
        assert!(summary.contains("Drives"));
        assert!(summary.contains("Win+E (unverified)"));
        assert_eq!(path, r"C:\Apps\LightCommander.exe");
    }
}
