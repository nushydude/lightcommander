use crate::settings::clamp_rect_to_monitor;
use crate::ui::theme::{
    Palette, ThemeKind, apply_control_theme, apply_immersive_dark_titlebar, load_app_icon,
};
use crate::update::{self, UpdateInfo};
use std::cell::Cell;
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
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, GWLP_USERDATA, GetClientRect,
    GetDlgCtrlID, GetMessageW, GetWindowLongPtrW, GetWindowRect, HMENU, IDC_ARROW, IDCANCEL, IDOK,
    IsDialogMessageW, IsWindow, LoadCursorW, MSG, PostQuitMessage, RegisterClassExW, SW_SHOWNORMAL,
    SendMessageW, SetForegroundWindow, SetWindowLongPtrW, ShowWindow, TranslateMessage, WM_CLOSE,
    WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_ERASEBKGND, WM_SETFONT,
    WNDCLASSEXW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_DLGMODALFRAME, WS_POPUP, WS_SYSMENU,
    WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::PCWSTR;

const UPDATE_DLG_SUBTITLE_ID: i32 = 902;
const UPDATE_DLG_GITHUB_ID: u16 = 903;
const EM_SETMARGINS_MSG: u32 = 0x00D3;
const EM_SETSEL_MSG: u32 = 0x00B1;
const EC_LEFTMARGIN: u32 = 0x0001;
const EC_RIGHTMARGIN: u32 = 0x0002;
const SS_NOPREFIX_STYLE: u32 = 0x0080;

struct UpdateDialogState {
    palette: Palette,
    paper_brush: HBRUSH,
    input_brush: HBRUSH,
    notes_edit: HWND,
    compare_url: String,
    done: Cell<bool>,
    accepted: Cell<bool>,
}

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn to_crlf(input: &str) -> String {
    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    normalized.replace('\n', "\r\n")
}

unsafe extern "system" fn update_dialog_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const UpdateDialogState;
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
            if ctrl == state.notes_edit {
                unsafe {
                    SetTextColor(hdc, state.palette.text);
                    SetBkColor(hdc, state.palette.input_bg);
                }
                windows::Win32::Foundation::LRESULT(state.input_brush.0 as isize)
            } else {
                let id = unsafe { GetDlgCtrlID(ctrl) };
                let color = if id == UPDATE_DLG_SUBTITLE_ID {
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
        WM_COMMAND => {
            let id = (w.0 & 0xFFFF) as i32;
            if id == IDOK.0 {
                state.accepted.set(true);
                state.done.set(true);
                return windows::Win32::Foundation::LRESULT(0);
            } else if id == IDCANCEL.0 {
                state.accepted.set(false);
                state.done.set(true);
                return windows::Win32::Foundation::LRESULT(0);
            } else if id == UPDATE_DLG_GITHUB_ID as i32 && !state.compare_url.is_empty() {
                let verb = wide_z("open");
                let url = wide_z(&state.compare_url);
                unsafe {
                    ShellExecuteW(
                        Some(hwnd),
                        PCWSTR(verb.as_ptr()),
                        PCWSTR(url.as_ptr()),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        SW_SHOWNORMAL,
                    );
                }
                return windows::Win32::Foundation::LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, w, l) }
        }
        WM_CLOSE => {
            state.accepted.set(false);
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

pub fn show_update_dialog(owner: HWND, info: &UpdateInfo, palette: &Palette) -> bool {
    static REGISTER: Once = Once::new();
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
    let class_name = wide_z("LightCommanderUpdateDialog");
    REGISTER.call_once(|| {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(update_dialog_proc),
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
    let s = |v: i32| ((v * dpi as i32 + 48) / 96).max(1);
    let win_w = s(540);
    let win_h = s(440);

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

    let title_w = wide_z("Update LightCommander");
    let dlg = unsafe {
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
    };
    let Ok(dlg) = dlg else {
        return false;
    };

    let dark = palette.kind == ThemeKind::Dark;
    let paper_brush = unsafe { CreateSolidBrush(palette.page) };
    let input_brush = unsafe { CreateSolidBrush(palette.input_bg) };
    let title_font = create_dialog_font("Segoe UI", s(18), 600);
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

    let title_text = wide_z(&format!("LightCommander v{} is available", info.version));
    let subtitle_text = wide_z(&format!(
        "You are running v{} · {} channel · SHA-256 verified",
        update::CURRENT_VERSION,
        info.channel.label()
    ));
    let cls_static = wide_z("STATIC");
    let cls_edit = wide_z("EDIT");
    let cls_button = wide_z("BUTTON");

    let title_lbl = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_static.as_ptr()),
            PCWSTR(title_text.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(SS_NOPREFIX_STYLE),
            margin,
            s(14),
            inner_w,
            s(24),
            Some(dlg),
            Some(HMENU(901 as *mut _)),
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
            WS_CHILD
                | WS_VISIBLE
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(SS_NOPREFIX_STYLE),
            margin,
            s(40),
            inner_w,
            s(20),
            Some(dlg),
            Some(HMENU(UPDATE_DLG_SUBTITLE_ID as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    let notes_top = s(68);
    let notes_h = (ch - notes_top - s(56)).max(s(80));
    let body_crlf = wide_z(&to_crlf(&info.changelog));
    let notes_edit = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_edit.as_ptr()),
            PCWSTR(body_crlf.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_VSCROLL
                | WS_TABSTOP
                | WS_BORDER
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                    (ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY) as u32,
                ),
            margin,
            notes_top,
            inner_w,
            notes_h,
            Some(dlg),
            Some(HMENU(904 as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };

    let btn_y = ch - s(42);
    let btn_h = s(28);
    let github_w = s(126);
    let later_w = s(86);
    let update_w = s(152);
    let gap = s(8);
    let update_x = cw - margin - update_w;
    let later_x = update_x - gap - later_w;

    let txt_github = wide_z("View on GitHub");
    let txt_later = wide_z("Later");
    let txt_update = wide_z("Update && Relaunch");

    let github_btn = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_button.as_ptr()),
            PCWSTR(txt_github.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_PUSHBUTTON as u32),
            margin,
            btn_y,
            github_w,
            btn_h,
            Some(dlg),
            Some(HMENU(UPDATE_DLG_GITHUB_ID as usize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    let later_btn = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_button.as_ptr()),
            PCWSTR(txt_later.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_PUSHBUTTON as u32),
            later_x,
            btn_y,
            later_w,
            btn_h,
            Some(dlg),
            Some(HMENU(IDCANCEL.0 as usize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    let accept_btn = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_button.as_ptr()),
            PCWSTR(txt_update.as_ptr()),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
            update_x,
            btn_y,
            update_w,
            btn_h,
            Some(dlg),
            Some(HMENU(IDOK.0 as usize as *mut _)),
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
        for ctrl in [subtitle_lbl, notes_edit, github_btn, later_btn, accept_btn] {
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
        if !notes_edit.0.is_null() {
            let h_pad = (s(8) & 0xFFFF) as isize;
            let _ = SendMessageW(
                notes_edit,
                EM_SETMARGINS_MSG,
                Some(WPARAM((EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize)),
                Some(LPARAM((h_pad << 16) | h_pad)),
            );
        }
    }

    let state = UpdateDialogState {
        palette: *palette,
        paper_brush,
        input_brush,
        notes_edit,
        compare_url: info.compare_url.clone(),
        done: Cell::new(false),
        accepted: Cell::new(false),
    };
    unsafe {
        SetWindowLongPtrW(
            dlg,
            GWLP_USERDATA,
            &state as *const UpdateDialogState as isize,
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
        if !notes_edit.0.is_null() {
            let _ = SendMessageW(notes_edit, EM_SETSEL_MSG, Some(WPARAM(0)), Some(LPARAM(0)));
        }
        if !accept_btn.0.is_null() {
            let _ = SetFocus(Some(accept_btn));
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

    let accepted = state.accepted.get();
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
    accepted
}
