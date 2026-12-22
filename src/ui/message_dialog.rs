use crate::settings::center_and_clamp_dialog;
use crate::ui::theme::{
    Palette, ThemeKind, ThemeResources, apply_control_theme, apply_immersive_dark_titlebar,
    load_app_icon, read_text_scale_factor,
};
use std::cell::Cell;
use std::sync::Once;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CreateFontW, CreateSolidBrush, DT_CALCRECT, DT_CENTER, DT_LEFT, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DeleteObject, DrawTextW, FONT_CHARSET,
    FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FillRect, GetDC, GetTextExtentPoint32W, HBRUSH,
    HDC, HFONT, HGDIOBJ, ReleaseDC, SelectObject, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, GWLP_USERDATA, GetClientRect,
    GetMessageW, GetWindowLongPtrW, HMENU, IDC_ARROW, IDCANCEL, IDOK, IsDialogMessageW, IsWindow,
    LoadCursorW, MSG, PostQuitMessage, RegisterClassExW, SW_SHOWNORMAL, SendMessageW,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowTextW, ShowWindow, TranslateMessage, WM_CLOSE,
    WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLORSTATIC, WM_ERASEBKGND, WM_PAINT, WM_SETFONT,
    WNDCLASSEXW, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_EX_DLGMODALFRAME, WS_POPUP, WS_SYSMENU,
    WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::PCWSTR;

const MSG_DLG_CLASS: &str = "LightCommanderMessageDialog";
const ID_BTN_COPY: i32 = 4501;
const ID_BTN_YES: i32 = 4502;
const ID_BTN_NO: i32 = 4503;
const ID_BTN_RETRY: i32 = 4504;
const ID_BTN_SKIP: i32 = 4505;
const ID_BTN_SKIP_ALL: i32 = 4506;
const IDC_MSG_HEADING: i32 = 4509;
const IDC_MSG_BODY: i32 = 4510;
const IDC_MSG_DETAIL: i32 = 4511;
const SS_NOPREFIX_STYLE: u32 = 0x0080;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageIcon {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageButtons {
    Ok,
    YesNo,
    OkCancel,
    RetrySkipAllCancel,
    /// `MessageResult::Skip` stands for going on.
    RetryContinueCancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageResult {
    Ok,
    Yes,
    No,
    Cancel,
    Retry,
    Skip,
    SkipAll,
}

pub struct MessageDialogOptions<'a> {
    pub title: &'a str,
    pub heading: Option<&'a str>,
    pub body: &'a str,
    pub details: Option<&'a str>,
    pub icon: MessageIcon,
    pub buttons: MessageButtons,
    pub default_button: MessageResult,
    pub copy_text: Option<&'a str>,
}

struct MessageDlgState {
    palette: Palette,
    brush_page: HBRUSH,
    brush_bar: HBRUSH,
    brush_divider: HBRUSH,
    brush_input: HBRUSH,
    font_icon: HFONT,
    icon_glyph: u16,
    icon_color: windows::Win32::Foundation::COLORREF,
    icon_rect: RECT,
    detail_frame_rc: Option<RECT>,
    detail_edit: HWND,
    footer_top: i32,
    copy_btn: HWND,
    copy_text: Option<String>,
    cancel_result: MessageResult,
    done: Cell<bool>,
    result: Cell<MessageResult>,
}

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn create_font(face: &str, height_px: i32, weight: i32) -> HFONT {
    let face_w = wide_z(face);
    unsafe {
        CreateFontW(
            -height_px.max(1),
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

fn copy_text_to_clipboard(owner: HWND, text: &str) -> bool {
    crate::shell::clipboard::copy_unicode_text_to_clipboard(owner, text).is_ok()
}

fn measure_text_width(hdc: HDC, text: &str) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let w: Vec<u16> = text.encode_utf16().collect();
    let mut sz = SIZE::default();
    if unsafe { GetTextExtentPoint32W(hdc, &w, &mut sz) }.as_bool() {
        sz.cx
    } else {
        (text.chars().count() as i32) * 8
    }
}

fn wrap_overlong_token<F: FnMut(&str) -> i32>(
    token: &str,
    max_w: i32,
    out: &mut Vec<String>,
    measure: &mut F,
) {
    let mut rest = token;
    while !rest.is_empty() {
        if measure(rest) <= max_w {
            out.push(rest.to_string());
            break;
        }
        let mut best_fit = 0usize;
        for (idx, ch) in rest.char_indices() {
            let next = idx + ch.len_utf8();
            if measure(&rest[..next]) <= max_w {
                best_fit = next;
            } else {
                break;
            }
        }
        if best_fit == 0 {
            best_fit = rest.chars().next().map_or(rest.len(), char::len_utf8);
        }
        let mut split_at = best_fit;
        let min_natural_w = (max_w * 35) / 100;
        let leading_bullet = if rest.starts_with("• ") {
            "• ".len()
        } else if rest.starts_with("- ") {
            "- ".len()
        } else {
            0
        };
        if let Some((sep_idx, sep_ch)) = rest[..best_fit]
            .char_indices()
            .rev()
            .find(|&(idx, ch)| idx > leading_bullet && matches!(ch, '\\' | '/' | '_' | '-' | '.'))
        {
            let candidate = sep_idx + sep_ch.len_utf8();
            if candidate > leading_bullet
                && candidate < best_fit
                && measure(&rest[..candidate]) >= min_natural_w
            {
                split_at = candidate;
            }
        }
        out.push(rest[..split_at].to_string());
        rest = &rest[split_at..];
    }
}

fn wrap_text_with_measurer<F: FnMut(&str) -> i32>(
    text: &str,
    max_w: i32,
    mut measure: F,
) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    if max_w <= 0 {
        return normalized.replace('\n', "\r\n");
    }
    let mut out_lines: Vec<String> = Vec::new();
    for raw_line in normalized.split('\n') {
        if raw_line.trim().is_empty() {
            out_lines.push(String::new());
            continue;
        }
        let mut tokens: Vec<String> = Vec::new();
        let trimmed_start = raw_line.trim_start();
        let indent = &raw_line[..raw_line.len() - trimmed_start.len()];
        let bullet_prefix = if trimmed_start.starts_with("• ") {
            Some("• ")
        } else if trimmed_start.starts_with("- ") {
            Some("- ")
        } else {
            None
        };
        if let Some(bullet) = bullet_prefix {
            let after_bullet = trimmed_start[bullet.len()..].trim_start();
            let mut words = after_bullet.split_whitespace();
            if let Some(first) = words.next() {
                tokens.push(format!("{indent}{bullet}{first}"));
                tokens.extend(words.map(ToString::to_string));
            } else {
                tokens.push(raw_line.to_string());
            }
        } else {
            let mut words = trimmed_start.split_whitespace();
            if let Some(first) = words.next() {
                tokens.push(format!("{indent}{first}"));
                tokens.extend(words.map(ToString::to_string));
            }
        }

        let mut cur = String::new();
        for tok in tokens {
            let candidate = if cur.is_empty() {
                tok.clone()
            } else {
                format!("{cur} {tok}")
            };
            if measure(&candidate) <= max_w {
                cur = candidate;
                continue;
            }
            if !cur.is_empty() {
                out_lines.push(std::mem::take(&mut cur));
            }
            if measure(&tok) <= max_w {
                cur = tok;
            } else {
                let mut parts = Vec::new();
                wrap_overlong_token(&tok, max_w, &mut parts, &mut measure);
                if let Some(last) = parts.pop() {
                    out_lines.extend(parts);
                    cur = last;
                }
            }
        }
        if !cur.is_empty() {
            out_lines.push(cur);
        }
    }
    out_lines.join("\r\n")
}

fn wrap_text_to_width(hdc: HDC, text: &str, max_w: i32) -> String {
    wrap_text_with_measurer(text, max_w, |s| measure_text_width(hdc, s))
}

fn measure_wrapped_height(hdc: HDC, font: HFONT, wrapped: &str, max_w: i32) -> i32 {
    if wrapped.is_empty() {
        return 0;
    }
    let mut measure_rc = RECT {
        left: 0,
        top: 0,
        right: max_w.max(1),
        bottom: 0,
    };
    let mut u16_buf: Vec<u16> = wrapped.encode_utf16().collect();
    unsafe {
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        DrawTextW(
            hdc,
            &mut u16_buf,
            &mut measure_rc,
            DT_LEFT | DT_WORDBREAK | DT_NOPREFIX | DT_CALCRECT,
        );
        SelectObject(hdc, old);
    }
    (measure_rc.bottom - measure_rc.top).max(0)
}

unsafe extern "system" fn message_dlg_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const MessageDlgState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, w, l) };
    }
    let st = unsafe { &*ptr };
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
            let hdc = unsafe { windows::Win32::Graphics::Gdi::BeginPaint(hwnd, &mut ps) };
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut rc);
            }
            let body_rc = RECT {
                left: 0,
                top: 0,
                right: rc.right,
                bottom: st.footer_top,
            };
            let div_rc = RECT {
                left: 0,
                top: st.footer_top,
                right: rc.right,
                bottom: (st.footer_top + 1).min(rc.bottom),
            };
            let foot_rc = RECT {
                left: 0,
                top: div_rc.bottom,
                right: rc.right,
                bottom: rc.bottom,
            };
            unsafe {
                FillRect(hdc, &body_rc, st.brush_page);
                FillRect(hdc, &div_rc, st.brush_divider);
                FillRect(hdc, &foot_rc, st.brush_bar);
                if let Some(frc) = st.detail_frame_rc {
                    FillRect(hdc, &frc, st.brush_divider);
                    let inner = RECT {
                        left: frc.left + 1,
                        top: frc.top + 1,
                        right: (frc.right - 1).max(frc.left + 1),
                        bottom: (frc.bottom - 1).max(frc.top + 1),
                    };
                    FillRect(hdc, &inner, st.brush_input);
                }
                let old_f = SelectObject(hdc, HGDIOBJ(st.font_icon.0));
                SetTextColor(hdc, st.icon_color);
                SetBkMode(hdc, TRANSPARENT);
                let mut glyph = [st.icon_glyph];
                let mut irc = st.icon_rect;
                DrawTextW(
                    hdc,
                    &mut glyph,
                    &mut irc,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
                SelectObject(hdc, old_f);
                let _ = windows::Win32::Graphics::Gdi::EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => {
            let hdc = HDC(w.0 as *mut _);
            let ctrl = HWND(l.0 as *mut _);
            if !st.detail_edit.0.is_null() && ctrl == st.detail_edit {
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
            unsafe {
                SetBkColor(HDC(w.0 as *mut _), st.palette.bar);
            }
            LRESULT(st.brush_bar.0 as isize)
        }
        WM_COMMAND => {
            let id = (w.0 & 0xFFFF) as i32;
            match id {
                x if x == IDOK.0 => {
                    st.result.set(MessageResult::Ok);
                    st.done.set(true);
                    return LRESULT(0);
                }
                x if x == IDCANCEL.0 => {
                    st.result.set(st.cancel_result);
                    st.done.set(true);
                    return LRESULT(0);
                }
                ID_BTN_YES => {
                    st.result.set(MessageResult::Yes);
                    st.done.set(true);
                    return LRESULT(0);
                }
                ID_BTN_NO => {
                    st.result.set(MessageResult::No);
                    st.done.set(true);
                    return LRESULT(0);
                }
                ID_BTN_RETRY => {
                    st.result.set(MessageResult::Retry);
                    st.done.set(true);
                    return LRESULT(0);
                }
                ID_BTN_SKIP => {
                    st.result.set(MessageResult::Skip);
                    st.done.set(true);
                    return LRESULT(0);
                }
                ID_BTN_SKIP_ALL => {
                    st.result.set(MessageResult::SkipAll);
                    st.done.set(true);
                    return LRESULT(0);
                }
                ID_BTN_COPY => {
                    if let Some(ref txt) = st.copy_text
                        && copy_text_to_clipboard(hwnd, txt)
                    {
                        let copied = wide_z("Copied!");
                        unsafe {
                            let _ = SetWindowTextW(st.copy_btn, PCWSTR(copied.as_ptr()));
                        }
                    }
                    return LRESULT(0);
                }
                _ => {}
            }
            unsafe { DefWindowProcW(hwnd, msg, w, l) }
        }
        WM_CLOSE => {
            st.result.set(st.cancel_result);
            st.done.set(true);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

fn button_defs(
    buttons: MessageButtons,
) -> (Vec<(i32, &'static str, MessageResult)>, MessageResult) {
    match buttons {
        MessageButtons::Ok => (vec![(IDOK.0, "OK", MessageResult::Ok)], MessageResult::Ok),
        MessageButtons::YesNo => (
            vec![
                (ID_BTN_YES, "Yes", MessageResult::Yes),
                (ID_BTN_NO, "No", MessageResult::No),
            ],
            MessageResult::No,
        ),
        MessageButtons::OkCancel => (
            vec![
                (IDOK.0, "OK", MessageResult::Ok),
                (IDCANCEL.0, "Cancel", MessageResult::Cancel),
            ],
            MessageResult::Cancel,
        ),
        MessageButtons::RetryContinueCancel => (
            vec![
                (ID_BTN_RETRY, "Try Again", MessageResult::Retry),
                (ID_BTN_SKIP, "Continue", MessageResult::Skip),
                (IDCANCEL.0, "Cancel", MessageResult::Cancel),
            ],
            MessageResult::Cancel,
        ),
        MessageButtons::RetrySkipAllCancel => (
            vec![
                (ID_BTN_RETRY, "Try Again", MessageResult::Retry),
                (ID_BTN_SKIP, "Skip", MessageResult::Skip),
                (ID_BTN_SKIP_ALL, "Skip All", MessageResult::SkipAll),
                (IDCANCEL.0, "Cancel", MessageResult::Cancel),
            ],
            MessageResult::Cancel,
        ),
    }
}

#[allow(dead_code)]
pub fn show_message_dialog(
    owner: HWND,
    theme: &ThemeResources,
    opts: &MessageDialogOptions<'_>,
) -> MessageResult {
    show_message_dialog_palette(owner, &theme.palette, opts)
}

pub fn show_message_dialog_palette(
    owner: HWND,
    palette: &Palette,
    opts: &MessageDialogOptions<'_>,
) -> MessageResult {
    static REGISTER: Once = Once::new();
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
    let class_name = wide_z(MSG_DLG_CLASS);
    REGISTER.call_once(|| {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(message_dlg_proc),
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

    let heading_font = create_font("Segoe UI", sf(16), 600);
    let body_font = create_font("Segoe UI", sf(14), 400);
    let detail_font = create_font("Segoe UI", sf(13), 400);
    let font_icon = create_font("Segoe Fluent Icons", s(26), 400);

    let (btn_defs, cancel_result) = button_defs(opts.buttons);
    let pad = s(20);
    let icon_sz = s(32);
    let icon_gap = s(14);
    let btn_h = s(32).max(sf(26));
    let btn_gap = s(8);
    let footer_h = btn_h + s(24);
    let detail_pad_x = s(10);
    let detail_pad_y = s(8);
    let max_detail_h = s(176);

    let hdc_measure = unsafe { GetDC(None) };
    let (max_btn_text_w, copy_w) = if !hdc_measure.is_invalid() {
        let old = unsafe { SelectObject(hdc_measure, HGDIOBJ(body_font.0)) };
        let max_bw = btn_defs
            .iter()
            .map(|(_, label, _)| measure_text_width(hdc_measure, label))
            .max()
            .unwrap_or(0);
        let cw = if opts.copy_text.is_some() {
            measure_text_width(hdc_measure, "Copy")
                .max(measure_text_width(hdc_measure, "Copied!"))
                .saturating_add(s(28))
                .max(s(84))
        } else {
            0
        };
        unsafe {
            SelectObject(hdc_measure, old);
        }
        (max_bw, cw)
    } else {
        (s(64), if opts.copy_text.is_some() { s(88) } else { 0 })
    };
    let btn_w = max_btn_text_w.saturating_add(s(28)).max(s(88));
    let copy_gap = if opts.copy_text.is_some() { s(16) } else { 0 };
    let n_btns = btn_defs.len() as i32;
    let min_btns_w = pad * 2 + copy_w + copy_gap + n_btns * btn_w + (n_btns - 1).max(0) * btn_gap;
    let has_details = opts.details.is_some_and(|d| !d.trim().is_empty());
    let base_w = if has_details || btn_defs.len() >= 4 {
        s(500)
    } else {
        s(450)
    };
    let client_w = base_w.max(min_btns_w).min(s(600));
    let text_x = pad + icon_sz + icon_gap;
    let text_w = (client_w - text_x - pad).max(s(180));
    let wrap_w = (text_w - s(4)).max(s(120));

    let heading_raw = opts.heading.map(str::trim).filter(|h| !h.is_empty());
    let body_raw = opts.body.trim();
    let details_raw = opts.details.map(str::trim).filter(|d| !d.is_empty());

    let (
        heading_display,
        heading_h,
        body_display,
        body_h,
        detail_display,
        detail_box_h,
        detail_vscroll,
    ) = if !hdc_measure.is_invalid() {
        let old = unsafe { SelectObject(hdc_measure, HGDIOBJ(heading_font.0)) };
        let (hd_disp, hd_h) = if let Some(h) = heading_raw {
            let wrapped = wrap_text_to_width(hdc_measure, h, wrap_w);
            let mh = measure_wrapped_height(hdc_measure, heading_font, &wrapped, text_w);
            (wrapped, mh)
        } else {
            (String::new(), 0)
        };

        unsafe {
            SelectObject(hdc_measure, HGDIOBJ(body_font.0));
        }
        let (bd_disp, bd_h) = if !body_raw.is_empty() {
            let wrapped = wrap_text_to_width(hdc_measure, body_raw, wrap_w);
            let mh = measure_wrapped_height(hdc_measure, body_font, &wrapped, text_w);
            (wrapped, mh)
        } else {
            (String::new(), 0)
        };

        unsafe {
            SelectObject(hdc_measure, HGDIOBJ(detail_font.0));
        }
        let (dt_disp, dt_box_h, dt_vscroll) = if let Some(d) = details_raw {
            let crlf = d
                .replace("\r\n", "\n")
                .replace('\r', "\n")
                .replace('\n', "\r\n");
            let edit_w_no_scroll = (text_w - 2 - detail_pad_x * 2).max(s(100));
            let wrapped =
                wrap_text_to_width(hdc_measure, &crlf, (edit_w_no_scroll - s(4)).max(s(80)));
            let mh = measure_wrapped_height(hdc_measure, detail_font, &wrapped, edit_w_no_scroll);
            let mut needed_h = mh + detail_pad_y * 2;
            let mut needs_scroll = false;
            if needed_h > max_detail_h {
                needs_scroll = true;
                let edit_w_scroll = (text_w - 2 - detail_pad_x - s(20)).max(s(80));
                let wrapped_scroll =
                    wrap_text_to_width(hdc_measure, &crlf, (edit_w_scroll - s(4)).max(s(80)));
                let mh_scroll = measure_wrapped_height(
                    hdc_measure,
                    detail_font,
                    &wrapped_scroll,
                    edit_w_scroll,
                );
                needed_h = mh_scroll + detail_pad_y * 2;
            }
            (crlf, needed_h.clamp(s(42), max_detail_h), needs_scroll)
        } else {
            (String::new(), 0, false)
        };

        unsafe {
            SelectObject(hdc_measure, old);
            ReleaseDC(None, hdc_measure);
        }
        (hd_disp, hd_h, bd_disp, bd_h, dt_disp, dt_box_h, dt_vscroll)
    } else {
        (
            heading_raw.unwrap_or("").to_string(),
            if heading_raw.is_some() { s(24) } else { 0 },
            body_raw.replace('\n', "\r\n"),
            if body_raw.is_empty() { 0 } else { s(44) },
            details_raw
                .unwrap_or("")
                .replace("\r\n", "\n")
                .replace('\r', "\n")
                .replace('\n', "\r\n"),
            if details_raw.is_some() { s(80) } else { 0 },
            false,
        )
    };

    let heading_y = pad;
    let mut cur_y = pad;
    if heading_h > 0 {
        cur_y += heading_h;
        if body_h > 0 || detail_box_h > 0 {
            cur_y += s(6);
        }
    }
    let body_y = cur_y;
    if body_h > 0 {
        cur_y += body_h;
        if detail_box_h > 0 {
            cur_y += s(10);
        }
    }
    let detail_y = cur_y;
    if detail_box_h > 0 {
        cur_y += detail_box_h;
    }
    let content_bottom = cur_y.max(pad + icon_sz);
    let footer_top = content_bottom + pad;
    let client_h = footer_top + 1 + footer_h;

    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
    let ex_style = WS_EX_DLGMODALFRAME;
    let mut win_rc = RECT {
        left: 0,
        top: 0,
        right: client_w,
        bottom: client_h,
    };
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut win_rc, style, false, ex_style, dpi);
    }
    let win_w = win_rc.right - win_rc.left;
    let win_h = win_rc.bottom - win_rc.top;
    let placed = center_and_clamp_dialog(owner, win_w, win_h);

    let title_w = wide_z(opts.title);
    let Ok(dlg) = (unsafe {
        CreateWindowExW(
            ex_style,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            style,
            placed.left,
            placed.top,
            placed.right - placed.left,
            placed.bottom - placed.top,
            if !owner.0.is_null() && IsWindow(Some(owner)).as_bool() {
                Some(owner)
            } else {
                None
            },
            None,
            Some(instance),
            None,
        )
    }) else {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(heading_font.0));
            let _ = DeleteObject(HGDIOBJ(body_font.0));
            let _ = DeleteObject(HGDIOBJ(detail_font.0));
            let _ = DeleteObject(HGDIOBJ(font_icon.0));
        }
        return cancel_result;
    };

    apply_immersive_dark_titlebar(dlg, palette);
    let dark = palette.kind == ThemeKind::Dark;
    let brush_page = unsafe { CreateSolidBrush(palette.page) };
    let brush_bar = unsafe { CreateSolidBrush(palette.bar) };
    let brush_divider = unsafe { CreateSolidBrush(palette.divider) };
    let brush_input = unsafe { CreateSolidBrush(palette.input_bg) };

    let mut actual_client = RECT::default();
    unsafe {
        let _ = GetClientRect(dlg, &mut actual_client);
    }
    let cw = actual_client.right - actual_client.left;
    let ch = actual_client.bottom - actual_client.top;
    let actual_footer_top = (ch - footer_h - 1).max(pad + icon_sz + s(8));
    let actual_text_w = (cw - text_x - pad).max(s(120));

    let cls_static = wide_z("STATIC");
    let cls_edit = wide_z("EDIT");
    let cls_button = wide_z("BUTTON");

    if heading_h > 0 {
        let heading_w = wide_z(&heading_display);
        let heading_lbl = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(cls_static.as_ptr()),
                PCWSTR(heading_w.as_ptr()),
                WS_CHILD
                    | WS_VISIBLE
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(SS_NOPREFIX_STYLE),
                text_x,
                heading_y,
                actual_text_w,
                heading_h,
                Some(dlg),
                Some(HMENU(IDC_MSG_HEADING as usize as *mut _)),
                Some(instance),
                None,
            )
            .unwrap_or_default()
        };
        if !heading_lbl.0.is_null() {
            unsafe {
                let _ = SendMessageW(
                    heading_lbl,
                    WM_SETFONT,
                    Some(WPARAM(heading_font.0 as usize)),
                    Some(LPARAM(0)),
                );
            }
        }
    }

    if body_h > 0 {
        let body_w = wide_z(&body_display);
        let max_body_h = (actual_footer_top - body_y - pad).max(s(20));
        let body_lbl = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(cls_static.as_ptr()),
                PCWSTR(body_w.as_ptr()),
                WS_CHILD
                    | WS_VISIBLE
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(SS_NOPREFIX_STYLE),
                text_x,
                body_y,
                actual_text_w,
                body_h.min(max_body_h),
                Some(dlg),
                Some(HMENU(IDC_MSG_BODY as usize as *mut _)),
                Some(instance),
                None,
            )
            .unwrap_or_default()
        };
        if !body_lbl.0.is_null() {
            unsafe {
                let _ = SendMessageW(
                    body_lbl,
                    WM_SETFONT,
                    Some(WPARAM(body_font.0 as usize)),
                    Some(LPARAM(0)),
                );
            }
        }
    }

    let mut detail_frame_rc = None;
    let mut detail_edit = HWND::default();
    if detail_box_h > 0 {
        let frame_bottom = (detail_y + detail_box_h).min(actual_footer_top - pad);
        let frame_h = (frame_bottom - detail_y).max(s(32));
        let frc = RECT {
            left: text_x,
            top: detail_y,
            right: text_x + actual_text_w,
            bottom: detail_y + frame_h,
        };
        let detail_w = wide_z(&detail_display);
        let edit_x = frc.left + 1 + detail_pad_x;
        let edit_right = if detail_vscroll {
            frc.right - 1
        } else {
            frc.right - 1 - detail_pad_x
        };
        let edit_w = (edit_right - edit_x).max(s(80));
        let edit_y = frc.top + detail_pad_y;
        let edit_h = (frame_h - detail_pad_y * 2).max(s(18));
        let mut edit_style = WS_CHILD
            | WS_VISIBLE
            | WS_TABSTOP
            | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32,
            );
        if detail_vscroll {
            edit_style |= WS_VSCROLL;
        }
        detail_edit = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(cls_edit.as_ptr()),
                PCWSTR(detail_w.as_ptr()),
                edit_style,
                edit_x,
                edit_y,
                edit_w,
                edit_h,
                Some(dlg),
                Some(HMENU(IDC_MSG_DETAIL as usize as *mut _)),
                Some(instance),
                None,
            )
            .unwrap_or_default()
        };
        if !detail_edit.0.is_null() {
            if palette.kind != ThemeKind::HighContrast {
                apply_control_theme(detail_edit, dark);
            }
            unsafe {
                let _ = SendMessageW(
                    detail_edit,
                    WM_SETFONT,
                    Some(WPARAM(detail_font.0 as usize)),
                    Some(LPARAM(0)),
                );
            }
            detail_frame_rc = Some(frc);
        }
    }

    let btn_y = actual_footer_top + 1 + (ch - actual_footer_top - 1 - btn_h) / 2;
    let mut copy_btn = HWND::default();
    if opts.copy_text.is_some() {
        let lbl = wide_z("Copy");
        copy_btn = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(cls_button.as_ptr()),
                PCWSTR(lbl.as_ptr()),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_TABSTOP
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_PUSHBUTTON as u32),
                pad,
                btn_y,
                copy_w,
                btn_h,
                Some(dlg),
                Some(HMENU(ID_BTN_COPY as usize as *mut _)),
                Some(instance),
                None,
            )
            .unwrap_or_default()
        };
        if !copy_btn.0.is_null() {
            if palette.kind != ThemeKind::HighContrast {
                apply_control_theme(copy_btn, dark);
            }
            unsafe {
                let _ = SendMessageW(
                    copy_btn,
                    WM_SETFONT,
                    Some(WPARAM(body_font.0 as usize)),
                    Some(LPARAM(0)),
                );
            }
        }
    }

    let total_bw = (btn_defs.len() as i32) * btn_w + ((btn_defs.len() as i32) - 1).max(0) * btn_gap;
    let start_x = (cw - pad - total_bw).max(pad);
    let mut focus_btn = HWND::default();
    for (idx, (id, label, res)) in btn_defs.iter().enumerate() {
        let is_def = *res == opts.default_button;
        let bx = start_x + (idx as i32) * (btn_w + btn_gap);
        let lbl_w = wide_z(label);
        let b_style = WS_CHILD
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
                PCWSTR(cls_button.as_ptr()),
                PCWSTR(lbl_w.as_ptr()),
                b_style,
                bx,
                btn_y,
                btn_w,
                btn_h,
                Some(dlg),
                Some(HMENU(*id as usize as *mut _)),
                Some(instance),
                None,
            )
            .unwrap_or_default()
        };
        if !b.0.is_null() {
            if palette.kind != ThemeKind::HighContrast {
                apply_control_theme(b, dark);
            }
            unsafe {
                let _ = SendMessageW(
                    b,
                    WM_SETFONT,
                    Some(WPARAM(body_font.0 as usize)),
                    Some(LPARAM(0)),
                );
            }
            if is_def || focus_btn.0.is_null() {
                focus_btn = b;
            }
        }
    }

    let (icon_glyph, icon_color) = match opts.icon {
        MessageIcon::Info => (0xE946u16, palette.focus),
        MessageIcon::Warning => (0xE7BAu16, palette.warm_accent),
        MessageIcon::Error => (0xEA39u16, palette.danger),
    };
    let state = MessageDlgState {
        palette: *palette,
        brush_page,
        brush_bar,
        brush_divider,
        brush_input,
        font_icon,
        icon_glyph,
        icon_color,
        icon_rect: RECT {
            left: pad,
            top: pad,
            right: pad + icon_sz,
            bottom: pad + icon_sz,
        },
        detail_frame_rc,
        detail_edit,
        footer_top: actual_footer_top,
        copy_btn,
        copy_text: opts.copy_text.map(|t| t.to_string()),
        cancel_result,
        done: Cell::new(false),
        result: Cell::new(cancel_result),
    };

    unsafe {
        SetWindowLongPtrW(
            dlg,
            GWLP_USERDATA,
            &state as *const MessageDlgState as isize,
        );
    }

    let owner_valid = !owner.0.is_null() && unsafe { IsWindow(Some(owner)).as_bool() };
    let was_enabled = owner_valid && unsafe { IsWindowEnabled(owner).as_bool() };
    if owner_valid {
        unsafe {
            let _ = EnableWindow(owner, false);
        }
    }
    unsafe {
        let _ = ShowWindow(dlg, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(dlg);
        if !focus_btn.0.is_null() {
            let _ = SetFocus(Some(focus_btn));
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

    let res = state.result.get();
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
        for obj in [
            HGDIOBJ(brush_page.0),
            HGDIOBJ(brush_bar.0),
            HGDIOBJ(brush_divider.0),
            HGDIOBJ(brush_input.0),
            HGDIOBJ(heading_font.0),
            HGDIOBJ(body_font.0),
            HGDIOBJ(detail_font.0),
            HGDIOBJ(font_icon.0),
        ] {
            if !obj.0.is_null() {
                let _ = DeleteObject(obj);
            }
        }
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_defs_cover_all_variants() {
        let (ok, cancel) = button_defs(MessageButtons::Ok);
        assert_eq!(ok.len(), 1);
        assert_eq!(cancel, MessageResult::Ok);

        let (yn, cancel) = button_defs(MessageButtons::YesNo);
        assert_eq!(yn.len(), 2);
        assert_eq!(cancel, MessageResult::No);

        let (oc, cancel) = button_defs(MessageButtons::OkCancel);
        assert_eq!(oc.len(), 2);
        assert_eq!(cancel, MessageResult::Cancel);

        let (rsac, cancel) = button_defs(MessageButtons::RetrySkipAllCancel);
        assert_eq!(rsac.len(), 4);
        assert_eq!(rsac[0].1, "Try Again");
        assert_eq!(rsac[1].1, "Skip");
        assert_eq!(rsac[2].1, "Skip All");
        assert_eq!(rsac[2].2, MessageResult::SkipAll);
        assert_eq!(rsac[3].1, "Cancel");
        assert_eq!(cancel, MessageResult::Cancel);

        let (rcc, cancel) = button_defs(MessageButtons::RetryContinueCancel);
        assert_eq!(rcc[1].1, "Continue");
        assert_eq!(rcc[1].2, MessageResult::Skip);
        assert_eq!(cancel, MessageResult::Cancel);
    }

    #[test]
    fn wrap_text_breaks_long_tokens_and_keeps_bullets_attached() {
        let mono_measure = |s: &str| (s.chars().count() as i32) * 10;
        let long_path = "• C:\\Users\\CDAND\\Pictures\\Screenshots\\april.carter.official_2025-12-31_DS7wvHdDDNy_3_635.jpg";
        let wrapped = wrap_text_with_measurer(long_path, 340, mono_measure);
        let lines: Vec<&str> = wrapped.split("\r\n").collect();
        assert!(lines.len() >= 2, "expected wrapped lines: {lines:?}");
        assert_ne!(
            lines[0].trim(),
            "•",
            "bullet must not be orphaned on its own line: {lines:?}"
        );
        assert!(lines[0].starts_with("• C:\\"));
        for line in &lines {
            assert!(
                mono_measure(line) <= 340,
                "line exceeded max width: {line:?} ({})",
                mono_measure(line)
            );
        }

        let prose = "Line one.\n\nLine two has normal words.";
        assert_eq!(
            wrap_text_with_measurer(prose, 200, mono_measure),
            "Line one.\r\n\r\nLine two has normal\r\nwords."
        );
    }
}
