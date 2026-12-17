use crate::settings::center_and_clamp_dialog;
use crate::shell::columns::{
    COL_NAME, ColumnDescriptor, DEFAULT_DETAILS_COLUMNS, normalize_details_columns,
};
use crate::ui::theme::{
    Palette, ThemeKind, apply_control_theme, apply_immersive_dark_titlebar, load_app_icon,
    read_text_scale_factor,
};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::sync::Once;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CreateFontW, CreateSolidBrush, DeleteObject, FONT_CHARSET,
    FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FillRect, HBRUSH, HDC, HFONT, HGDIOBJ, SetBkColor,
    SetTextColor,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    LIST_VIEW_ITEM_STATE_FLAGS, LVCF_FMT, LVCF_WIDTH, LVCFMT_LEFT, LVCOLUMNW, LVIF_STATE,
    LVIF_TEXT, LVIS_FOCUSED, LVIS_SELECTED, LVIS_STATEIMAGEMASK, LVITEMW, LVM_DELETEALLITEMS,
    LVM_ENSUREVISIBLE, LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETCOLUMNWIDTH,
    LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMSTATE, LVN_ITEMCHANGED, LVS_EX_CHECKBOXES,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_NOCOLUMNHEADER, LVS_REPORT, LVS_SHOWSELALWAYS,
    LVS_SINGLESEL, NMHDR, NMLISTVIEW, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, EN_CHANGE, ES_AUTOHSCROLL, GWLP_USERDATA, GetClientRect, GetMessageW,
    GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, HMENU, IDC_ARROW, IDCANCEL, IDOK,
    IsDialogMessageW, IsWindow, LoadCursorW, MSG, PostQuitMessage, RegisterClassExW, SW_SHOWNORMAL,
    SendMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowTextW, ShowWindow,
    TranslateMessage, WM_CLOSE, WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC,
    WM_ERASEBKGND, WM_NOTIFY, WM_PAINT, WM_SETFONT, WNDCLASSEXW, WS_CAPTION, WS_CHILD,
    WS_CLIPCHILDREN, WS_EX_DLGMODALFRAME, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{PCWSTR, PWSTR};

const CHOOSE_COLS_CLASS: &str = "LightCommanderChooseColsDialog";
const IDC_COL_FILTER: i32 = 4601;
const IDC_COL_LIST: i32 = 4602;
const IDC_COL_UP: i32 = 4603;
const IDC_COL_DOWN: i32 = 4604;
const IDC_COL_RESET: i32 = 4605;
const EM_SETCUEBANNER_MSG: u32 = 0x1501;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialogColumnRow {
    pub canonical_name: String,
    pub display_name: String,
    pub checked: bool,
    pub locked: bool,
}

pub fn build_dialog_rows(
    catalog: &[ColumnDescriptor],
    selected: &[String],
    filter: &str,
) -> Vec<DialogColumnRow> {
    let filter_low = filter.trim().to_ascii_lowercase();
    let matches_filter = |disp: &str, canon: &str| -> bool {
        if filter_low.is_empty() {
            return true;
        }
        disp.to_ascii_lowercase().contains(&filter_low)
            || canon.to_ascii_lowercase().contains(&filter_low)
    };

    let normalized_sel = normalize_details_columns(selected);
    let mut selected_set: HashSet<String> = HashSet::new();
    let mut rows: Vec<DialogColumnRow> = Vec::new();

    for canon in &normalized_sel {
        selected_set.insert(canon.to_ascii_lowercase());
        let display_name = catalog
            .iter()
            .find(|d| d.canonical_name.eq_ignore_ascii_case(canon))
            .map(|d| d.display_name.clone())
            .unwrap_or_else(|| canon.rsplit('.').next().unwrap_or(canon).to_string());
        if matches_filter(&display_name, canon) {
            rows.push(DialogColumnRow {
                canonical_name: canon.clone(),
                display_name,
                checked: true,
                locked: canon.eq_ignore_ascii_case(COL_NAME),
            });
        }
    }

    for desc in catalog {
        let key = desc.canonical_name.to_ascii_lowercase();
        if selected_set.contains(&key) {
            continue;
        }
        if matches_filter(&desc.display_name, &desc.canonical_name) {
            rows.push(DialogColumnRow {
                canonical_name: desc.canonical_name.clone(),
                display_name: desc.display_name.clone(),
                checked: false,
                locked: false,
            });
        }
    }

    rows
}

pub fn move_selected_column(selected: &mut Vec<String>, canonical: &str, delta: isize) -> bool {
    let Some(idx) = selected
        .iter()
        .position(|c| c.eq_ignore_ascii_case(canonical))
    else {
        return false;
    };
    if idx == 0 {
        return false; // COL_NAME is always pinned at index 0
    }
    let target = (idx as isize + delta).clamp(1, (selected.len() - 1) as isize) as usize;
    if target == idx {
        return false;
    }
    let item = selected.remove(idx);
    selected.insert(target, item);
    true
}

struct ChooseColsState<'a> {
    palette: Palette,
    brush_page: HBRUSH,
    brush_bar: HBRUSH,
    brush_divider: HBRUSH,
    brush_input: HBRUSH,
    footer_top: i32,
    filter_frame_rc: RECT,
    list_frame_rc: RECT,
    hwnd_filter: HWND,
    hwnd_list: HWND,
    hwnd_up: HWND,
    hwnd_down: HWND,
    catalog: &'a [ColumnDescriptor],
    selected: RefCell<Vec<String>>,
    displayed_rows: RefCell<Vec<DialogColumnRow>>,
    filter_text: RefCell<String>,
    selected_row: Cell<Option<usize>>,
    suppress_events: Cell<bool>,
    done: Cell<bool>,
    accepted: Cell<bool>,
}

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn get_hwnd_text(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len as usize + 1];
    let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..copied.max(0) as usize])
}

fn create_font(height_px: i32, weight: i32) -> HFONT {
    let face = wide_z("Segoe UI");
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
            PCWSTR(face.as_ptr()),
        )
    }
}

fn repopulate_list(st: &ChooseColsState<'_>, focus_canonical: Option<&str>) {
    st.suppress_events.set(true);
    let rows = build_dialog_rows(st.catalog, &st.selected.borrow(), &st.filter_text.borrow());
    unsafe {
        SendMessageW(st.hwnd_list, LVM_DELETEALLITEMS, None, None);
    }
    let mut target_idx: Option<usize> = None;
    for (idx, row) in rows.iter().enumerate() {
        let label = if row.locked {
            format!("{} (Always first)", row.display_name)
        } else {
            row.display_name.clone()
        };
        let mut label_w = wide_z(&label);
        let item = LVITEMW {
            mask: LVIF_TEXT,
            iItem: idx as i32,
            iSubItem: 0,
            pszText: PWSTR(label_w.as_mut_ptr()),
            ..Default::default()
        };
        let inserted = unsafe {
            SendMessageW(
                st.hwnd_list,
                LVM_INSERTITEMW,
                None,
                Some(LPARAM(&item as *const _ as isize)),
            )
            .0
        };
        if inserted >= 0 {
            let state_bits = if row.checked { 2u32 << 12 } else { 1u32 << 12 };
            let st_item = LVITEMW {
                stateMask: LVIS_STATEIMAGEMASK,
                state: LIST_VIEW_ITEM_STATE_FLAGS(state_bits),
                ..Default::default()
            };
            unsafe {
                SendMessageW(
                    st.hwnd_list,
                    LVM_SETITEMSTATE,
                    Some(WPARAM(inserted as usize)),
                    Some(LPARAM(&st_item as *const _ as isize)),
                );
            }
            if focus_canonical.is_some_and(|c| c.eq_ignore_ascii_case(&row.canonical_name)) {
                target_idx = Some(inserted as usize);
            }
        }
    }
    *st.displayed_rows.borrow_mut() = rows;
    st.selected_row.set(target_idx);
    if let Some(sel) = target_idx {
        let sel_item = LVITEMW {
            stateMask: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
            state: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
            ..Default::default()
        };
        unsafe {
            SendMessageW(
                st.hwnd_list,
                LVM_SETITEMSTATE,
                Some(WPARAM(sel)),
                Some(LPARAM(&sel_item as *const _ as isize)),
            );
            SendMessageW(st.hwnd_list, LVM_ENSUREVISIBLE, Some(WPARAM(sel)), None);
        }
    }
    st.suppress_events.set(false);
    update_move_buttons(st);
}

fn update_move_buttons(st: &ChooseColsState<'_>) {
    let filter_empty = st.filter_text.borrow().trim().is_empty();
    let sel_vec = st.selected.borrow();
    let (can_up, can_down) = if !filter_empty {
        (false, false)
    } else if let Some(row_idx) = st.selected_row.get()
        && let Some(row) = st.displayed_rows.borrow().get(row_idx)
        && row.checked
        && !row.locked
        && let Some(pos) = sel_vec
            .iter()
            .position(|c| c.eq_ignore_ascii_case(&row.canonical_name))
    {
        (pos > 1, pos + 1 < sel_vec.len())
    } else {
        (false, false)
    };
    unsafe {
        if !st.hwnd_up.0.is_null() {
            let _ = EnableWindow(st.hwnd_up, can_up);
        }
        if !st.hwnd_down.0.is_null() {
            let _ = EnableWindow(st.hwnd_down, can_down);
        }
    }
}

unsafe extern "system" fn choose_cols_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const ChooseColsState<'_>;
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
                for frc in [st.filter_frame_rc, st.list_frame_rc] {
                    FillRect(hdc, &frc, st.brush_divider);
                    let inner = RECT {
                        left: frc.left + 1,
                        top: frc.top + 1,
                        right: (frc.right - 1).max(frc.left + 1),
                        bottom: (frc.bottom - 1).max(frc.top + 1),
                    };
                    FillRect(hdc, &inner, st.brush_input);
                }
                let _ = windows::Win32::Graphics::Gdi::EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => {
            let hdc = HDC(w.0 as *mut _);
            unsafe {
                SetTextColor(hdc, st.palette.text);
                SetBkColor(hdc, st.palette.page);
            }
            LRESULT(st.brush_page.0 as isize)
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(w.0 as *mut _);
            unsafe {
                SetTextColor(hdc, st.palette.text);
                SetBkColor(hdc, st.palette.input_bg);
            }
            LRESULT(st.brush_input.0 as isize)
        }
        WM_CTLCOLORBTN => {
            let ctrl = HWND(l.0 as *mut _);
            let is_body_btn = ctrl == st.hwnd_up
                || ctrl == st.hwnd_down
                || unsafe {
                    windows::Win32::UI::WindowsAndMessaging::GetDlgCtrlID(ctrl) == IDC_COL_RESET
                };
            let (color, brush) = if is_body_btn {
                (st.palette.page, st.brush_page)
            } else {
                (st.palette.bar, st.brush_bar)
            };
            unsafe {
                SetBkColor(HDC(w.0 as *mut _), color);
            }
            LRESULT(brush.0 as isize)
        }
        WM_NOTIFY => {
            if st.suppress_events.get() {
                return LRESULT(0);
            }
            let nm = unsafe { &*(l.0 as *const NMHDR) };
            if nm.idFrom == IDC_COL_LIST as usize && nm.code == LVN_ITEMCHANGED {
                let nmlv = unsafe { &*(l.0 as *const NMLISTVIEW) };
                if (nmlv.uChanged & LVIF_STATE).0 != 0 && nmlv.iItem >= 0 {
                    let idx = nmlv.iItem as usize;
                    if (nmlv.uNewState & LVIS_SELECTED.0) != 0 {
                        st.selected_row.set(Some(idx));
                        update_move_buttons(st);
                    }
                    let old_check = ((nmlv.uOldState & LVIS_STATEIMAGEMASK.0) >> 12) == 2;
                    let new_check = ((nmlv.uNewState & LVIS_STATEIMAGEMASK.0) >> 12) == 2;
                    if old_check != new_check
                        && let Some(row) = st.displayed_rows.borrow().get(idx).cloned()
                    {
                        if row.locked && !new_check {
                            st.suppress_events.set(true);
                            let keep_item = LVITEMW {
                                stateMask: LVIS_STATEIMAGEMASK,
                                state: LIST_VIEW_ITEM_STATE_FLAGS(2u32 << 12),
                                ..Default::default()
                            };
                            unsafe {
                                SendMessageW(
                                    st.hwnd_list,
                                    LVM_SETITEMSTATE,
                                    Some(WPARAM(idx)),
                                    Some(LPARAM(&keep_item as *const _ as isize)),
                                );
                            }
                            st.suppress_events.set(false);
                        } else if !row.locked {
                            let mut sel = st.selected.borrow_mut();
                            if new_check {
                                if !sel
                                    .iter()
                                    .any(|c| c.eq_ignore_ascii_case(&row.canonical_name))
                                {
                                    sel.push(row.canonical_name.clone());
                                }
                            } else {
                                sel.retain(|c| !c.eq_ignore_ascii_case(&row.canonical_name));
                            }
                            let next = normalize_details_columns(&sel);
                            *sel = next;
                            drop(sel);
                            if let Some(r) = st.displayed_rows.borrow_mut().get_mut(idx) {
                                r.checked = new_check;
                            }
                            update_move_buttons(st);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (w.0 & 0xFFFF) as i32;
            let code = ((w.0 >> 16) & 0xFFFF) as u32;
            if id == IDC_COL_FILTER && code == EN_CHANGE && !st.suppress_events.get() {
                *st.filter_text.borrow_mut() = get_hwnd_text(st.hwnd_filter);
                repopulate_list(st, None);
                return LRESULT(0);
            }
            match id {
                x if x == IDOK.0 => {
                    st.accepted.set(true);
                    st.done.set(true);
                    return LRESULT(0);
                }
                x if x == IDCANCEL.0 => {
                    st.accepted.set(false);
                    st.done.set(true);
                    return LRESULT(0);
                }
                IDC_COL_UP | IDC_COL_DOWN => {
                    let delta = if id == IDC_COL_UP { -1 } else { 1 };
                    let target_canon = st.selected_row.get().and_then(|r| {
                        st.displayed_rows
                            .borrow()
                            .get(r)
                            .map(|row| row.canonical_name.clone())
                    });
                    if let Some(canon) = target_canon {
                        let moved =
                            move_selected_column(&mut st.selected.borrow_mut(), &canon, delta);
                        if moved {
                            repopulate_list(st, Some(&canon));
                        }
                    }
                    return LRESULT(0);
                }
                IDC_COL_RESET => {
                    *st.selected.borrow_mut() = DEFAULT_DETAILS_COLUMNS
                        .iter()
                        .map(|s| (*s).to_string())
                        .collect();
                    *st.filter_text.borrow_mut() = String::new();
                    st.suppress_events.set(true);
                    let empty = wide_z("");
                    unsafe {
                        let _ = SetWindowTextW(st.hwnd_filter, PCWSTR(empty.as_ptr()));
                    }
                    st.suppress_events.set(false);
                    repopulate_list(st, None);
                    return LRESULT(0);
                }
                _ => {}
            }
            unsafe { DefWindowProcW(hwnd, msg, w, l) }
        }
        WM_CLOSE => {
            st.accepted.set(false);
            st.done.set(true);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

pub fn show_choose_details_dialog(
    owner: HWND,
    palette: &Palette,
    catalog: &[ColumnDescriptor],
    current_columns: &[String],
) -> Option<Vec<String>> {
    static REGISTER: Once = Once::new();
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
    let class_name = wide_z(CHOOSE_COLS_CLASS);
    REGISTER.call_once(|| {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(choose_cols_proc),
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

    let font_body = create_font(sf(13), 400);
    let font_heading = create_font(sf(14), 600);

    let client_w = s(470);
    let client_h = s(500);
    let pad = s(18);
    let side_btn_w = s(96);
    let btn_h = s(30).max(sf(24));
    let footer_h = btn_h + s(22);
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
    let placed = center_and_clamp_dialog(
        owner,
        win_rc.right - win_rc.left,
        win_rc.bottom - win_rc.top,
    );
    let title_w = wide_z("Choose Details");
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
            let _ = DeleteObject(HGDIOBJ(font_body.0));
            let _ = DeleteObject(HGDIOBJ(font_heading.0));
        }
        return None;
    };

    apply_immersive_dark_titlebar(dlg, palette);
    let dark = palette.kind == ThemeKind::Dark;
    let brush_page = unsafe { CreateSolidBrush(palette.page) };
    let brush_bar = unsafe { CreateSolidBrush(palette.bar) };
    let brush_divider = unsafe { CreateSolidBrush(palette.divider) };
    let brush_input = unsafe { CreateSolidBrush(palette.input_bg) };

    let mut actual_rc = RECT::default();
    unsafe {
        let _ = GetClientRect(dlg, &mut actual_rc);
    }
    let cw = actual_rc.right - actual_rc.left;
    let ch = actual_rc.bottom - actual_rc.top;
    let footer_top = ch - footer_h - 1;

    let cls_static = wide_z("STATIC");
    let cls_edit = wide_z("EDIT");
    let cls_button = wide_z("BUTTON");
    let cls_lv: Vec<u16> = unsafe { WC_LISTVIEWW.as_wide() }
        .iter()
        .copied()
        .chain(Some(0))
        .collect();

    let hdr_h = s(22);
    let hdr_txt = wide_z("Select the columns to show in Detailed view:");
    let hdr_lbl = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_static.as_ptr()),
            PCWSTR(hdr_txt.as_ptr()),
            WS_CHILD | WS_VISIBLE,
            pad,
            pad,
            cw - pad * 2,
            hdr_h,
            Some(dlg),
            None,
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };

    let list_w = cw - pad * 2 - side_btn_w - s(12);
    let filter_top = pad + hdr_h + s(8);
    let filter_box_h = s(28).max(sf(24));
    let filter_frame_rc = RECT {
        left: pad,
        top: filter_top,
        right: pad + list_w,
        bottom: filter_top + filter_box_h,
    };
    let edit_h = (filter_box_h - s(8)).max(sf(16));
    let edit_y = filter_top + (filter_box_h - edit_h) / 2;
    let hwnd_filter = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_edit.as_ptr()),
            PCWSTR::null(),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            filter_frame_rc.left + s(8),
            edit_y,
            list_w - s(16),
            edit_h,
            Some(dlg),
            Some(HMENU(IDC_COL_FILTER as usize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    if !hwnd_filter.0.is_null() {
        let cue = wide_z("Search details...");
        unsafe {
            SendMessageW(
                hwnd_filter,
                EM_SETCUEBANNER_MSG,
                Some(WPARAM(1)),
                Some(LPARAM(cue.as_ptr() as isize)),
            );
        }
    }

    let list_top = filter_frame_rc.bottom + s(10);
    let list_bottom = footer_top - pad;
    let list_frame_rc = RECT {
        left: pad,
        top: list_top,
        right: pad + list_w,
        bottom: list_bottom,
    };
    let hwnd_list = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_lv.as_ptr()),
            PCWSTR::null(),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | WS_VSCROLL
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                    LVS_REPORT | LVS_SINGLESEL | LVS_NOCOLUMNHEADER | LVS_SHOWSELALWAYS,
                ),
            list_frame_rc.left + 1,
            list_frame_rc.top + 1,
            (list_w - 2).max(120),
            (list_bottom - list_top - 2).max(100),
            Some(dlg),
            Some(HMENU(IDC_COL_LIST as usize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    if !hwnd_list.0.is_null() {
        unsafe {
            let ex = LVS_EX_CHECKBOXES | LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
            SendMessageW(
                hwnd_list,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(ex as usize)),
                Some(LPARAM(ex as isize)),
            );
            let col = LVCOLUMNW {
                mask: LVCF_FMT | LVCF_WIDTH,
                fmt: LVCFMT_LEFT,
                cx: (list_w - s(26)).max(100),
                ..Default::default()
            };
            SendMessageW(
                hwnd_list,
                LVM_INSERTCOLUMNW,
                Some(WPARAM(0)),
                Some(LPARAM(&col as *const _ as isize)),
            );
            SendMessageW(
                hwnd_list,
                LVM_SETCOLUMNWIDTH,
                Some(WPARAM(0)),
                Some(LPARAM((list_w - s(26)).max(100) as isize)),
            );
            // Color the ListView to match palette
            SendMessageW(
                hwnd_list,
                0x1001,
                Some(WPARAM(0)),
                Some(LPARAM(palette.input_bg.0 as isize)),
            );
            SendMessageW(
                hwnd_list,
                0x1026,
                Some(WPARAM(0)),
                Some(LPARAM(palette.input_bg.0 as isize)),
            );
            SendMessageW(
                hwnd_list,
                0x1024,
                Some(WPARAM(0)),
                Some(LPARAM(palette.text.0 as isize)),
            );
        }
        if palette.kind != ThemeKind::HighContrast {
            apply_control_theme(hwnd_list, dark);
        }
    }

    let side_x = list_frame_rc.right + s(12);
    let mk_btn = |id: i32, text: &str, x: i32, y: i32, w: i32, is_def: bool| -> HWND {
        let lbl = wide_z(text);
        let bstyle = WS_CHILD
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
                PCWSTR(lbl.as_ptr()),
                bstyle,
                x,
                y,
                w,
                btn_h,
                Some(dlg),
                Some(HMENU(id as usize as *mut _)),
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
                    Some(WPARAM(font_body.0 as usize)),
                    Some(LPARAM(0)),
                );
            }
        }
        b
    };

    let hwnd_up = mk_btn(IDC_COL_UP, "Move Up", side_x, list_top, side_btn_w, false);
    let hwnd_down = mk_btn(
        IDC_COL_DOWN,
        "Move Down",
        side_x,
        list_top + btn_h + s(8),
        side_btn_w,
        false,
    );
    let _hwnd_reset = mk_btn(
        IDC_COL_RESET,
        "Reset",
        side_x,
        list_top + (btn_h + s(8)) * 2 + s(10),
        side_btn_w,
        false,
    );

    let foot_btn_w = s(92);
    let foot_btn_y = footer_top + 1 + (ch - footer_top - 1 - btn_h) / 2;
    let cancel_x = cw - pad - foot_btn_w;
    let ok_x = cancel_x - s(8) - foot_btn_w;
    let _hwnd_ok = mk_btn(IDOK.0, "OK", ok_x, foot_btn_y, foot_btn_w, true);
    let _hwnd_cancel = mk_btn(
        IDCANCEL.0, "Cancel", cancel_x, foot_btn_y, foot_btn_w, false,
    );

    unsafe {
        if !hdr_lbl.0.is_null() {
            let _ = SendMessageW(
                hdr_lbl,
                WM_SETFONT,
                Some(WPARAM(font_heading.0 as usize)),
                Some(LPARAM(0)),
            );
        }
        for h in [hwnd_filter, hwnd_list] {
            if !h.0.is_null() {
                let _ = SendMessageW(
                    h,
                    WM_SETFONT,
                    Some(WPARAM(font_body.0 as usize)),
                    Some(LPARAM(0)),
                );
            }
        }
        if palette.kind != ThemeKind::HighContrast && !hwnd_filter.0.is_null() {
            apply_control_theme(hwnd_filter, dark);
        }
    }

    let state = ChooseColsState {
        palette: *palette,
        brush_page,
        brush_bar,
        brush_divider,
        brush_input,
        footer_top,
        filter_frame_rc,
        list_frame_rc,
        hwnd_filter,
        hwnd_list,
        hwnd_up,
        hwnd_down,
        catalog,
        selected: RefCell::new(normalize_details_columns(current_columns)),
        displayed_rows: RefCell::new(Vec::new()),
        filter_text: RefCell::new(String::new()),
        selected_row: Cell::new(None),
        suppress_events: Cell::new(false),
        done: Cell::new(false),
        accepted: Cell::new(false),
    };

    unsafe {
        SetWindowLongPtrW(
            dlg,
            GWLP_USERDATA,
            &state as *const ChooseColsState<'_> as isize,
        );
    }
    repopulate_list(&state, None);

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
        if !hwnd_filter.0.is_null() {
            let _ = SetFocus(Some(hwnd_filter));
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

    let result = if state.accepted.get() {
        Some(normalize_details_columns(&state.selected.borrow()))
    } else {
        None
    };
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
            HGDIOBJ(font_body.0),
            HGDIOBJ(font_heading.0),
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
    use crate::shell::columns::{
        COL_DATE_CREATED, COL_DATE_MODIFIED, COL_SIZE, builtin_column_descriptors,
    };

    #[test]
    fn build_dialog_rows_shows_checked_first_then_alphabetical_and_filters() {
        let mut catalog = builtin_column_descriptors();
        catalog.push(ColumnDescriptor {
            canonical_name: "System.Author".to_string(),
            display_name: "Authors".to_string(),
            default_width_dip: 160,
            right_align: false,
            pkey: None,
        });
        catalog.sort_by(|a, b| a.display_name.cmp(&b.display_name));

        let selected = vec![COL_NAME.to_string(), COL_DATE_CREATED.to_string()];
        let rows = build_dialog_rows(&catalog, &selected, "");
        assert_eq!(rows[0].canonical_name, COL_NAME);
        assert!(rows[0].locked && rows[0].checked);
        assert_eq!(rows[1].canonical_name, COL_DATE_CREATED);
        assert!(!rows[1].locked && rows[1].checked);
        assert!(rows.iter().skip(2).all(|r| !r.checked));

        let filtered = build_dialog_rows(&catalog, &selected, "auth");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].canonical_name, "System.Author");
        assert!(!filtered[0].checked);
    }

    #[test]
    fn move_selected_column_never_moves_name_and_clamps_bounds() {
        let mut sel = vec![
            COL_NAME.to_string(),
            COL_DATE_MODIFIED.to_string(),
            COL_DATE_CREATED.to_string(),
            COL_SIZE.to_string(),
        ];
        assert!(!move_selected_column(&mut sel, COL_NAME, 1));
        assert!(!move_selected_column(&mut sel, COL_DATE_MODIFIED, -1));
        assert!(move_selected_column(&mut sel, COL_DATE_CREATED, -1));
        assert_eq!(
            sel,
            vec![
                COL_NAME.to_string(),
                COL_DATE_CREATED.to_string(),
                COL_DATE_MODIFIED.to_string(),
                COL_SIZE.to_string(),
            ]
        );
    }
}
