use crate::model::location::WidePath;
use crate::settings::center_and_clamp_dialog;
use crate::shell::file_ops::{
    FileIdentity, capture_file_identity, rename_item_safe, validate_entry_name,
};
use crate::ui::theme::{
    Palette, ThemeKind, apply_control_theme, apply_immersive_dark_titlebar, load_app_icon,
    read_text_scale_factor,
};
use regex_lite::RegexBuilder;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Once;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CreateFontW, CreateSolidBrush, DeleteObject, FONT_CHARSET,
    FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FillRect, HBRUSH, HDC, HFONT, HGDIOBJ,
    InvalidateRect, SetBkColor, SetTextColor,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDRF_DODEFAULT, CDRF_NEWFONT, CDRF_NOTIFYITEMDRAW, LVCF_FMT,
    LVCF_SUBITEM, LVCF_TEXT, LVCF_WIDTH, LVCFMT_LEFT, LVCOLUMNW, LVIF_TEXT, LVM_GETHEADER,
    LVM_INSERTCOLUMNW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMCOUNT, LVS_EX_DOUBLEBUFFER,
    LVS_EX_FULLROWSELECT, LVS_NOSORTHEADER, LVS_OWNERDATA, LVS_REPORT, LVS_SHOWSELALWAYS,
    LVS_SINGLESEL, LVSICF_NOINVALIDATEALL, LVSICF_NOSCROLL, NMHDR, NMLVCUSTOMDRAW, NMLVDISPINFOW,
    WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CreateWindowExW, DefWindowProcW,
    DestroyWindow, DispatchMessageW, ES_AUTOHSCROLL, GWLP_USERDATA, GetClientRect, GetDlgCtrlID,
    GetMessageW, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, HMENU, IDC_ARROW,
    IDCANCEL, IDOK, IsDialogMessageW, IsWindow, LoadCursorW, MSG, PostQuitMessage,
    RegisterClassExW, SW_SHOWNORMAL, SendMessageW, SetForegroundWindow, SetWindowLongPtrW,
    SetWindowTextW, ShowWindow, TranslateMessage, WINDOW_STYLE, WM_CLOSE, WM_COMMAND,
    WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_ERASEBKGND, WM_NOTIFY, WM_SETFONT,
    WNDCLASSEXW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_DLGMODALFRAME, WS_POPUP, WS_SYSMENU,
    WS_TABSTOP, WS_VISIBLE,
};
use windows::core::PCWSTR;

const ID_MR_TITLE: i32 = 3401;
const ID_MR_FIND_EDIT: i32 = 3402;
const ID_MR_REPLACE_EDIT: i32 = 3403;
const ID_MR_CHK_REGEX: i32 = 3404;
const ID_MR_PREFIX_EDIT: i32 = 3405;
const ID_MR_SUFFIX_EDIT: i32 = 3406;
const ID_MR_CHK_EXT: i32 = 3407;
const ID_MR_CHK_COUNTER: i32 = 3408;
const ID_MR_START_EDIT: i32 = 3409;
const ID_MR_STEP_EDIT: i32 = 3410;
const ID_MR_DIGITS_EDIT: i32 = 3411;
const ID_MR_PREVIEW_LIST: i32 = 3412;
const ID_MR_STATUS: i32 = 3413;
const ID_MR_SUBTITLE: i32 = 3414;

const BM_GETCHECK_MSG: u32 = 0x00F0;
const BM_SETCHECK_MSG: u32 = 0x00F1;
const BST_CHECKED_VAL: isize = 1;
const EM_SETMARGINS_MSG: u32 = 0x00D3;
const EC_LEFTMARGIN: u32 = 0x0001;
const EC_RIGHTMARGIN: u32 = 0x0002;
const SS_NOPREFIX_STYLE: u32 = 0x0080;
const EN_CHANGE_CODE: u16 = 0x0300;
const BN_CLICKED_CODE: u16 = 0;

const LVM_SETBKCOLOR_MSG: u32 = 0x1001;
const LVM_SETTEXTCOLOR_MSG: u32 = 0x1024;
const LVM_SETTEXTBKCOLOR_MSG: u32 = 0x1026;
const LVN_GETDISPINFOW_CODE: u32 = (-177i32) as u32;
const NM_CUSTOMDRAW_CODE: u32 = (-12i32) as u32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultiRenameItem {
    pub name: String,
    pub is_dir: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultiRenameSpec {
    pub find: String,
    pub replace: String,
    pub use_regex: bool,
    pub case_sensitive: bool,
    pub prefix: String,
    pub suffix: String,
    pub append_counter: bool,
    pub counter_start: i64,
    pub counter_step: i64,
    pub counter_digits: usize,
    pub apply_to_extension: bool,
}

impl Default for MultiRenameSpec {
    fn default() -> Self {
        Self {
            find: String::new(),
            replace: String::new(),
            use_regex: false,
            case_sensitive: false,
            prefix: String::new(),
            suffix: String::new(),
            append_counter: false,
            counter_start: 1,
            counter_step: 1,
            counter_digits: 2,
            apply_to_extension: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultiRenameEntry {
    pub old_name: String,
    pub new_name: String,
    pub changed: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MultiRenamePlan {
    pub entries: Vec<MultiRenameEntry>,
    pub regex_error: Option<String>,
    pub changed_count: usize,
    pub error_count: usize,
}

impl MultiRenamePlan {
    pub fn can_apply(&self) -> bool {
        self.regex_error.is_none() && self.error_count == 0 && self.changed_count > 0
    }

    pub fn rename_pairs(&self) -> Vec<(String, String)> {
        self.entries
            .iter()
            .filter(|e| e.changed && e.error.is_none())
            .map(|e| (e.old_name.clone(), e.new_name.clone()))
            .collect()
    }
}

fn split_stem_ext(name: &str, is_dir: bool) -> (&str, &str) {
    if is_dir {
        return (name, "");
    }
    if let Some(dot) = name.rfind('.')
        && dot > 0
        && dot + 1 < name.len()
    {
        return (&name[..dot], &name[dot..]);
    }
    (name, "")
}

fn format_counter(start: i64, step: i64, index: usize, digits: usize) -> String {
    let width = digits.clamp(1, 8);
    let val = start.saturating_add(step.saturating_mul(index as i64));
    if val < 0 {
        format!("-{:0width$}", val.unsigned_abs(), width = width)
    } else {
        format!("{val:0width$}", width = width)
    }
}

fn replace_literal(input: &str, needle: &str, replacement: &str, case_sensitive: bool) -> String {
    if needle.is_empty() {
        return input.to_string();
    }
    if case_sensitive {
        return input.replace(needle, replacement);
    }
    if input.is_ascii() && needle.is_ascii() {
        let lower_in = input.to_ascii_lowercase();
        let lower_needle = needle.to_ascii_lowercase();
        let mut out = String::with_capacity(input.len());
        let mut pos = 0;
        while let Some(rel) = lower_in[pos..].find(&lower_needle) {
            let hit = pos + rel;
            out.push_str(&input[pos..hit]);
            out.push_str(replacement);
            pos = hit + needle.len();
        }
        out.push_str(&input[pos..]);
        return out;
    }
    // Unicode-safe case-insensitive literal replacement via escaped regex.
    let mut escaped = String::with_capacity(needle.len() * 2);
    for ch in needle.chars() {
        if matches!(
            ch,
            '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$'
        ) {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    match RegexBuilder::new(&escaped).case_insensitive(true).build() {
        Ok(re) => re
            .replace_all(input, regex_lite::NoExpand(replacement))
            .into_owned(),
        Err(_) => input.to_string(),
    }
}

/// Pure multi-rename transformation and collision/validation planner.
pub fn compute_multi_rename_plan(
    items: &[MultiRenameItem],
    existing_names: &[String],
    spec: &MultiRenameSpec,
) -> MultiRenamePlan {
    let compiled_regex = if spec.use_regex && !spec.find.is_empty() {
        match RegexBuilder::new(&spec.find)
            .case_insensitive(!spec.case_sensitive)
            .build()
        {
            Ok(re) => Some(re),
            Err(err) => {
                let entries = items
                    .iter()
                    .map(|item| MultiRenameEntry {
                        old_name: item.name.clone(),
                        new_name: item.name.clone(),
                        changed: false,
                        error: None,
                    })
                    .collect();
                return MultiRenamePlan {
                    entries,
                    regex_error: Some(format!("Regex error: {err}")),
                    changed_count: 0,
                    error_count: 0,
                };
            }
        }
    } else {
        None
    };

    let explicit_counter_token =
        spec.prefix.contains("[N]") || spec.suffix.contains("[N]") || spec.replace.contains("[N]");

    let mut entries = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let counter_str = format_counter(
            spec.counter_start,
            spec.counter_step,
            idx,
            spec.counter_digits,
        );
        let prefix = spec.prefix.replace("[N]", &counter_str);
        let suffix = spec.suffix.replace("[N]", &counter_str);
        let replace = spec.replace.replace("[N]", &counter_str);

        let (base_part, ext_part) = if spec.apply_to_extension {
            (item.name.as_str(), "")
        } else {
            split_stem_ext(&item.name, item.is_dir)
        };

        let replaced_base = if spec.find.is_empty() {
            base_part.to_string()
        } else if let Some(ref re) = compiled_regex {
            re.replace_all(base_part, replace.as_str()).into_owned()
        } else {
            replace_literal(base_part, &spec.find, &replace, spec.case_sensitive)
        };

        let mut new_name = String::with_capacity(
            prefix.len() + replaced_base.len() + suffix.len() + counter_str.len() + ext_part.len(),
        );
        new_name.push_str(&prefix);
        new_name.push_str(&replaced_base);
        new_name.push_str(&suffix);
        if spec.append_counter && !explicit_counter_token {
            new_name.push_str(&counter_str);
        }
        new_name.push_str(ext_part);

        let changed = new_name != item.name;
        let error = if changed {
            validate_entry_name(&new_name).err().map(str::to_string)
        } else {
            None
        };

        entries.push(MultiRenameEntry {
            old_name: item.name.clone(),
            new_name,
            changed,
            error,
        });
    }

    // Build case-insensitive collision sets (Windows filesystem semantics).
    let batch_old_lower: HashSet<String> = items.iter().map(|it| it.name.to_lowercase()).collect();
    let surviving_external: HashSet<String> = existing_names
        .iter()
        .map(|n| n.to_lowercase())
        .filter(|lower| !batch_old_lower.contains(lower))
        .collect();

    let mut target_counts: HashMap<String, usize> = HashMap::with_capacity(entries.len());
    for entry in &entries {
        *target_counts
            .entry(entry.new_name.to_lowercase())
            .or_insert(0) += 1;
    }

    let mut changed_count = 0usize;
    let mut error_count = 0usize;
    for entry in &mut entries {
        if entry.changed {
            changed_count += 1;
        }
        if entry.error.is_none() {
            let lower_new = entry.new_name.to_lowercase();
            if target_counts.get(&lower_new).copied().unwrap_or(0) > 1 {
                entry.error = Some("Duplicate target name".to_string());
            } else if entry.changed && surviving_external.contains(&lower_new) {
                entry.error = Some("Conflicts with existing item".to_string());
            }
        }
        if entry.error.is_some() {
            error_count += 1;
        }
    }

    MultiRenamePlan {
        entries,
        regex_error: None,
        changed_count,
        error_count,
    }
}

/// Convert validated `(old_name, new_name)` batch pairs into safe sequential rename steps.
/// When any target overlaps another source in the batch (e.g. swap `a->b, b->a` or shift `1->2, 2->3`),
/// routes colliding sources through unique temporary names first so no step fails mid-batch.
#[cfg(test)]
pub fn plan_safe_rename_steps(pairs: &[(String, String)]) -> Vec<(String, String)> {
    plan_safe_rename_steps_indexed(pairs)
        .into_iter()
        .map(|(_, from, to)| (from, to))
        .collect()
}

/// Same as `plan_safe_rename_steps`, tagging each step with its source item index in `pairs`.
pub fn plan_safe_rename_steps_indexed(pairs: &[(String, String)]) -> Vec<(usize, String, String)> {
    let old_set: HashSet<String> = pairs.iter().map(|(o, _)| o.to_lowercase()).collect();
    let needs_hop = pairs.iter().any(|(o, n)| {
        let lo = o.to_lowercase();
        let ln = n.to_lowercase();
        lo != ln && old_set.contains(&ln)
    });
    if !needs_hop {
        return pairs
            .iter()
            .enumerate()
            .map(|(i, (o, n))| (i, o.clone(), n.clone()))
            .collect();
    }

    let mut used: HashSet<String> = old_set;
    for (_, n) in pairs {
        used.insert(n.to_lowercase());
    }

    let mut phase1 = Vec::with_capacity(pairs.len());
    let mut phase2 = Vec::with_capacity(pairs.len());
    for (idx, (old_name, new_name)) in pairs.iter().enumerate() {
        let mut salt = 0u32;
        let tmp = loop {
            let candidate = if salt == 0 {
                format!(".__lc_mr_{idx}_{old_name}")
            } else {
                format!(".__lc_mr_{idx}_{salt}_{old_name}")
            };
            let lower = candidate.to_lowercase();
            if !used.contains(&lower) {
                used.insert(lower);
                break candidate;
            }
            salt += 1;
        };
        phase1.push((idx, old_name.clone(), tmp.clone()));
        phase2.push((idx, tmp, new_name.clone()));
    }
    phase1.extend(phase2);
    phase1
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BatchRenameOutcome {
    Completed {
        count: usize,
        identities: Vec<Option<FileIdentity>>,
    },
    Failed {
        error: String,
        rolled_back: usize,
        /// `(current_name_on_disk, intended_original_name, rollback_error)`
        unresolved: Vec<(String, String, String)>,
    },
}

impl BatchRenameOutcome {
    pub fn format_error(&self) -> Option<String> {
        let BatchRenameOutcome::Failed {
            error,
            rolled_back,
            unresolved,
        } = self
        else {
            return None;
        };
        if unresolved.is_empty() {
            if *rolled_back > 0 {
                Some(format!(
                    "{error}\n\nRolled back {rolled_back} completed rename step(s) to restore original names."
                ))
            } else {
                Some(error.clone())
            }
        } else {
            let mut msg = format!(
                "{error}\n\nSome items could not be automatically restored ({} unresolved):",
                unresolved.len()
            );
            for (cur, orig, rb_err) in unresolved.iter().take(8) {
                msg.push_str(&format!("\n• '{cur}' → '{orig}': {rb_err}"));
            }
            if unresolved.len() > 8 {
                msg.push_str(&format!("\n… and {} more.", unresolved.len() - 8));
            }
            Some(msg)
        }
    }
}

/// Execute a batch rename with `FileIdentity` tracking and automatic reverse-order rollback
/// if any step (including temporary hop steps) fails mid-batch.
pub fn execute_batch_rename(
    dir: &WidePath,
    pairs: &[(String, String)],
    expected_ids: Option<&[Option<FileIdentity>]>,
) -> BatchRenameOutcome {
    let mut identities: Vec<Option<FileIdentity>> = Vec::with_capacity(pairs.len());
    for (idx, (old_name, _)) in pairs.iter().enumerate() {
        let old_u16: Vec<u16> = old_name.encode_utf16().collect();
        let path = dir.join_child(&old_u16);
        let current_id = capture_file_identity(&path);
        if let Some(exp_slice) = expected_ids
            && let Some(Some(exp)) = exp_slice.get(idx)
            && current_id != Some(*exp)
        {
            return BatchRenameOutcome::Failed {
                error: format!(
                    "Item '{old_name}' changed or was replaced since the original rename."
                ),
                rolled_back: 0,
                unresolved: Vec::new(),
            };
        }
        identities.push(current_id);
    }

    execute_batch_rename_with(pairs, &identities, |from_n, to_n, expected_id| {
        let from_u16: Vec<u16> = from_n.encode_utf16().collect();
        rename_item_safe(dir, &from_u16, to_n, expected_id).map(|_| ())
    })
}

fn execute_batch_rename_with<F>(
    pairs: &[(String, String)],
    identities: &[Option<FileIdentity>],
    mut rename_fn: F,
) -> BatchRenameOutcome
where
    F: FnMut(&str, &str, Option<FileIdentity>) -> Result<(), String>,
{
    let steps = plan_safe_rename_steps_indexed(pairs);
    let mut completed: Vec<(usize, String, String)> = Vec::with_capacity(steps.len());

    for (item_idx, from_n, to_n) in steps {
        let item_id = identities.get(item_idx).copied().flatten();
        match rename_fn(&from_n, &to_n, item_id) {
            Ok(()) => completed.push((item_idx, from_n, to_n)),
            Err(err) => {
                let mut rolled_back = 0usize;
                let mut unresolved = Vec::new();
                for (rb_idx, orig_from, moved_to) in completed.into_iter().rev() {
                    let rb_id = identities.get(rb_idx).copied().flatten();
                    match rename_fn(&moved_to, &orig_from, rb_id) {
                        Ok(()) => rolled_back += 1,
                        Err(rb_err) => unresolved.push((moved_to, orig_from, rb_err)),
                    }
                }
                return BatchRenameOutcome::Failed {
                    error: err,
                    rolled_back,
                    unresolved,
                };
            }
        }
    }

    BatchRenameOutcome::Completed {
        count: pairs.len(),
        identities: identities.to_vec(),
    }
}

// ---------------------------------------------------------------------------
// Win32 Modal Dialog UI
// ---------------------------------------------------------------------------

struct MultiRenameDlgState<'a> {
    palette: Palette,
    paper_brush: HBRUSH,
    input_brush: HBRUSH,
    items: &'a [MultiRenameItem],
    existing_names: &'a [String],
    find_edit: HWND,
    replace_edit: HWND,
    chk_regex: HWND,
    prefix_edit: HWND,
    suffix_edit: HWND,
    chk_ext: HWND,
    chk_counter: HWND,
    start_edit: HWND,
    step_edit: HWND,
    digits_edit: HWND,
    preview_lv: HWND,
    status_lbl: HWND,
    ok_btn: HWND,
    plan: RefCell<MultiRenamePlan>,
    disp_buf: RefCell<Vec<u16>>,
    accepted: Cell<bool>,
    done: Cell<bool>,
    suppress_updates: Cell<bool>,
}

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn read_edit_text(hwnd: HWND) -> String {
    if hwnd.0.is_null() {
        return String::new();
    }
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if copied <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..copied as usize])
}

fn is_checked(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    unsafe { SendMessageW(hwnd, BM_GETCHECK_MSG, None, None).0 == BST_CHECKED_VAL }
}

fn set_ctrl_text(hwnd: HWND, text: &str) {
    if !hwnd.0.is_null() {
        let w = wide_z(text);
        unsafe {
            let _ = SetWindowTextW(hwnd, PCWSTR(w.as_ptr()));
        }
    }
}

fn read_spec_from_controls(st: &MultiRenameDlgState<'_>) -> MultiRenameSpec {
    let counter_start = read_edit_text(st.start_edit)
        .trim()
        .parse::<i64>()
        .unwrap_or(1);
    let counter_step = read_edit_text(st.step_edit)
        .trim()
        .parse::<i64>()
        .unwrap_or(1);
    let counter_digits = read_edit_text(st.digits_edit)
        .trim()
        .parse::<usize>()
        .unwrap_or(2)
        .clamp(1, 8);
    MultiRenameSpec {
        find: read_edit_text(st.find_edit),
        replace: read_edit_text(st.replace_edit),
        use_regex: is_checked(st.chk_regex),
        case_sensitive: false,
        prefix: read_edit_text(st.prefix_edit),
        suffix: read_edit_text(st.suffix_edit),
        append_counter: is_checked(st.chk_counter),
        counter_start,
        counter_step,
        counter_digits,
        apply_to_extension: is_checked(st.chk_ext),
    }
}

fn recompute_and_refresh_preview(st: &MultiRenameDlgState<'_>) {
    if st.suppress_updates.get() {
        return;
    }
    let spec = read_spec_from_controls(st);
    let plan = compute_multi_rename_plan(st.items, st.existing_names, &spec);

    let status_text = if let Some(ref err) = plan.regex_error {
        err.clone()
    } else if plan.error_count > 0 {
        format!(
            "{} conflict{} or invalid name{} — resolve before renaming",
            plan.error_count,
            if plan.error_count == 1 { "" } else { "s" },
            if plan.error_count == 1 { "" } else { "s" }
        )
    } else if plan.changed_count == 0 {
        format!("No changes yet ({} items selected)", plan.entries.len())
    } else {
        format!(
            "{} of {} items will be renamed",
            plan.changed_count,
            plan.entries.len()
        )
    };
    let can_apply = plan.can_apply();
    let count = plan.entries.len();
    *st.plan.borrow_mut() = plan;

    set_ctrl_text(st.status_lbl, &status_text);
    if !st.ok_btn.0.is_null() {
        unsafe {
            let _ = EnableWindow(st.ok_btn, can_apply);
        }
    }
    if !st.preview_lv.0.is_null() {
        unsafe {
            let _ = SendMessageW(
                st.preview_lv,
                LVM_SETITEMCOUNT,
                Some(WPARAM(count)),
                Some(LPARAM((LVSICF_NOINVALIDATEALL | LVSICF_NOSCROLL) as isize)),
            );
            let _ = InvalidateRect(Some(st.preview_lv), None, true);
        }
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

unsafe extern "system" fn multi_rename_dlg_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const MultiRenameDlgState<'_>;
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
            LRESULT(1)
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(w.0 as *mut _);
            unsafe {
                SetTextColor(hdc, st.palette.text);
                SetBkColor(hdc, st.palette.input_bg);
            }
            LRESULT(st.input_brush.0 as isize)
        }
        WM_CTLCOLORSTATIC => {
            let hdc = HDC(w.0 as *mut _);
            let ctrl = HWND(l.0 as *mut _);
            let id = unsafe { GetDlgCtrlID(ctrl) };
            let color = if id == ID_MR_SUBTITLE {
                st.palette.secondary
            } else if id == ID_MR_STATUS {
                let plan = st.plan.borrow();
                if plan.regex_error.is_some() || plan.error_count > 0 {
                    st.palette.danger
                } else if plan.changed_count > 0 {
                    st.palette.focus
                } else {
                    st.palette.secondary
                }
            } else {
                st.palette.text
            };
            unsafe {
                SetTextColor(hdc, color);
                SetBkColor(hdc, st.palette.page);
            }
            LRESULT(st.paper_brush.0 as isize)
        }
        WM_CTLCOLORBTN => {
            unsafe {
                SetBkColor(HDC(w.0 as *mut _), st.palette.page);
            }
            LRESULT(st.paper_brush.0 as isize)
        }
        WM_COMMAND => {
            let id = (w.0 & 0xFFFF) as i32;
            let code = ((w.0 >> 16) & 0xFFFF) as u16;
            if id == IDOK.0 && code == BN_CLICKED_CODE {
                if st.plan.borrow().can_apply() {
                    st.accepted.set(true);
                    st.done.set(true);
                }
                return LRESULT(0);
            }
            if id == IDCANCEL.0 && code == BN_CLICKED_CODE {
                st.accepted.set(false);
                st.done.set(true);
                return LRESULT(0);
            }
            let is_edit_change = code == EN_CHANGE_CODE
                && matches!(
                    id,
                    ID_MR_FIND_EDIT
                        | ID_MR_REPLACE_EDIT
                        | ID_MR_PREFIX_EDIT
                        | ID_MR_SUFFIX_EDIT
                        | ID_MR_START_EDIT
                        | ID_MR_STEP_EDIT
                        | ID_MR_DIGITS_EDIT
                );
            let is_chk_click = code == BN_CLICKED_CODE
                && matches!(id, ID_MR_CHK_REGEX | ID_MR_CHK_EXT | ID_MR_CHK_COUNTER);
            if is_edit_change || is_chk_click {
                recompute_and_refresh_preview(st);
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, w, l) }
        }
        WM_NOTIFY => {
            let hdr = unsafe { &*(l.0 as *const NMHDR) };
            if hdr.hwndFrom == st.preview_lv {
                if hdr.code == LVN_GETDISPINFOW_CODE {
                    let disp = unsafe { &mut *(l.0 as *mut NMLVDISPINFOW) };
                    if (disp.item.mask & LVIF_TEXT) != Default::default() {
                        let row = disp.item.iItem as usize;
                        let col = disp.item.iSubItem;
                        let plan = st.plan.borrow();
                        let text: &str = if let Some(entry) = plan.entries.get(row) {
                            match col {
                                0 => &entry.old_name,
                                1 => &entry.new_name,
                                _ => {
                                    if let Some(ref err) = entry.error {
                                        err.as_str()
                                    } else if entry.changed {
                                        "Renamed"
                                    } else {
                                        "Unchanged"
                                    }
                                }
                            }
                        } else {
                            ""
                        };
                        let mut buf = st.disp_buf.borrow_mut();
                        buf.clear();
                        buf.extend(text.encode_utf16());
                        buf.push(0);
                        disp.item.pszText = windows::core::PWSTR(buf.as_mut_ptr());
                    }
                    return LRESULT(0);
                }
                if hdr.code == NM_CUSTOMDRAW_CODE {
                    let cd = unsafe { &mut *(l.0 as *mut NMLVCUSTOMDRAW) };
                    match cd.nmcd.dwDrawStage {
                        CDDS_PREPAINT => return LRESULT(CDRF_NOTIFYITEMDRAW as isize),
                        CDDS_ITEMPREPAINT => {
                            let row = cd.nmcd.dwItemSpec;
                            let plan = st.plan.borrow();
                            if let Some(entry) = plan.entries.get(row) {
                                cd.clrTextBk = st.palette.input_bg;
                                cd.clrText = if entry.error.is_some() {
                                    st.palette.danger
                                } else if entry.changed {
                                    st.palette.text
                                } else {
                                    st.palette.secondary
                                };
                            }
                            return LRESULT(CDRF_NEWFONT as isize);
                        }
                        _ => return LRESULT(CDRF_DODEFAULT as isize),
                    }
                }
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

/// Show the themed modal Multi-Rename dialog.
/// Returns `Some(pairs)` of `(old_name, new_name)` for changed items if the user confirmed, or `None` if canceled.
pub fn show_multi_rename_dialog(
    owner: HWND,
    palette: &Palette,
    items: &[MultiRenameItem],
    existing_names: &[String],
) -> Option<Vec<(String, String)>> {
    if items.is_empty() {
        return None;
    }

    static REGISTER: Once = Once::new();
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
    let class_name = wide_z("LightCommanderMultiRenameDialog");
    REGISTER.call_once(|| {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(multi_rename_dlg_proc),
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

    let win_w = s(680);
    let win_h = s(510).max(sf(440));
    let rect = center_and_clamp_dialog(owner, win_w, win_h);
    let dlg_w = (rect.right - rect.left).max(1);
    let dlg_h = (rect.bottom - rect.top).max(1);

    let title_w = wide_z("Multi-Rename");
    let dlg = unsafe {
        CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            WS_POPUP | WS_CAPTION | WS_SYSMENU,
            rect.left,
            rect.top,
            dlg_w,
            dlg_h,
            Some(owner),
            None,
            Some(instance),
            None,
        )
    };
    let Ok(dlg) = dlg else {
        return None;
    };

    let dark = palette.kind == ThemeKind::Dark;
    let hc = palette.kind == ThemeKind::HighContrast;
    let paper_brush = unsafe { CreateSolidBrush(palette.page) };
    let input_brush = unsafe { CreateSolidBrush(palette.input_bg) };
    let title_font = create_dialog_font("Segoe UI", sf(17), 600);
    let body_font = create_dialog_font("Segoe UI", sf(13), 400);

    apply_immersive_dark_titlebar(dlg, palette);

    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(dlg, &mut client);
    }
    let cw = client.right - client.left;
    let ch = client.bottom - client.top;
    let margin = s(16);
    let inner_w = (cw - margin * 2).max(1);

    let cls_static = wide_z("STATIC");
    let cls_edit = wide_z("EDIT");
    let cls_button = wide_z("BUTTON");
    let noprefix = WINDOW_STYLE(SS_NOPREFIX_STYLE);
    let edit_style =
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
    let chk_style = WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32);

    let mut all_body_ctrls: Vec<HWND> = Vec::new();
    let mut edit_ctrls: Vec<HWND> = Vec::new();

    let make_static = |text: &str, id: i32, x: i32, y: i32, w: i32, h: i32| -> HWND {
        let tw = wide_z(text);
        unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(cls_static.as_ptr()),
                PCWSTR(tw.as_ptr()),
                WS_CHILD | WS_VISIBLE | noprefix,
                x,
                y,
                w,
                h,
                Some(dlg),
                Some(HMENU(id as isize as *mut _)),
                Some(instance),
                None,
            )
            .unwrap_or_default()
        }
    };
    let make_edit = |text: &str, id: i32, x: i32, y: i32, w: i32, h: i32| -> HWND {
        let tw = wide_z(text);
        unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(cls_edit.as_ptr()),
                PCWSTR(tw.as_ptr()),
                edit_style,
                x,
                y,
                w,
                h,
                Some(dlg),
                Some(HMENU(id as isize as *mut _)),
                Some(instance),
                None,
            )
            .unwrap_or_default()
        }
    };
    let make_chk = |text: &str, id: i32, x: i32, y: i32, w: i32, h: i32| -> HWND {
        let tw = wide_z(text);
        unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(cls_button.as_ptr()),
                PCWSTR(tw.as_ptr()),
                chk_style,
                x,
                y,
                w,
                h,
                Some(dlg),
                Some(HMENU(id as isize as *mut _)),
                Some(instance),
                None,
            )
            .unwrap_or_default()
        }
    };

    let row_h = sf(24).max(s(24));
    let lbl_h = sf(20).max(s(20));
    let mut y = s(12);

    let title_str = format!("Multi-Rename ({} items)", items.len());
    let title_lbl = make_static(
        &title_str,
        ID_MR_TITLE,
        margin,
        y,
        inner_w,
        sf(24).max(s(24)),
    );
    y += sf(26).max(s(26));

    let sub_lbl = make_static(
        "Use [N] in Prefix, Suffix, or Replace to place the counter anywhere.",
        ID_MR_SUBTITLE,
        margin,
        y,
        inner_w,
        lbl_h,
    );
    all_body_ctrls.push(sub_lbl);
    y += lbl_h + s(8);

    // Row 1: Find / Replace / Regex
    let lbl_w = s(56);
    let chk_w = s(106);
    let gap = s(8);
    let pair_edit_w = ((inner_w - lbl_w * 2 - chk_w - gap * 4) / 2).max(s(80));
    let lbl_y_off = (row_h - lbl_h) / 2;

    let x_find_lbl = margin;
    let x_find_edit = x_find_lbl + lbl_w;
    let x_repl_lbl = x_find_edit + pair_edit_w + gap;
    let x_repl_edit = x_repl_lbl + lbl_w;
    let x_chk = x_repl_edit + pair_edit_w + gap;

    all_body_ctrls.push(make_static(
        "Find:",
        0,
        x_find_lbl,
        y + lbl_y_off,
        lbl_w,
        lbl_h,
    ));
    let find_edit = make_edit("", ID_MR_FIND_EDIT, x_find_edit, y, pair_edit_w, row_h);
    all_body_ctrls.push(find_edit);
    edit_ctrls.push(find_edit);

    all_body_ctrls.push(make_static(
        "Replace:",
        0,
        x_repl_lbl,
        y + lbl_y_off,
        lbl_w,
        lbl_h,
    ));
    let replace_edit = make_edit("", ID_MR_REPLACE_EDIT, x_repl_edit, y, pair_edit_w, row_h);
    all_body_ctrls.push(replace_edit);
    edit_ctrls.push(replace_edit);

    let chk_regex = make_chk("Regex", ID_MR_CHK_REGEX, x_chk, y, chk_w, row_h);
    all_body_ctrls.push(chk_regex);
    y += row_h + s(8);

    // Row 2: Prefix / Suffix / Include ext
    all_body_ctrls.push(make_static(
        "Prefix:",
        0,
        x_find_lbl,
        y + lbl_y_off,
        lbl_w,
        lbl_h,
    ));
    let prefix_edit = make_edit("", ID_MR_PREFIX_EDIT, x_find_edit, y, pair_edit_w, row_h);
    all_body_ctrls.push(prefix_edit);
    edit_ctrls.push(prefix_edit);

    all_body_ctrls.push(make_static(
        "Suffix:",
        0,
        x_repl_lbl,
        y + lbl_y_off,
        lbl_w,
        lbl_h,
    ));
    let suffix_edit = make_edit("", ID_MR_SUFFIX_EDIT, x_repl_edit, y, pair_edit_w, row_h);
    all_body_ctrls.push(suffix_edit);
    edit_ctrls.push(suffix_edit);

    let chk_ext = make_chk("Include ext", ID_MR_CHK_EXT, x_chk, y, chk_w, row_h);
    all_body_ctrls.push(chk_ext);
    y += row_h + s(8);

    // Row 3: Append Counter / Start / Step / Digits
    let counter_chk_w = s(156);
    let num_lbl_w = s(44);
    let num_edit_w = s(52);
    let mut cx = margin;
    let chk_counter = make_chk(
        "Append counter",
        ID_MR_CHK_COUNTER,
        cx,
        y,
        counter_chk_w,
        row_h,
    );
    all_body_ctrls.push(chk_counter);
    cx += counter_chk_w + gap;

    all_body_ctrls.push(make_static(
        "Start:",
        0,
        cx,
        y + lbl_y_off,
        num_lbl_w,
        lbl_h,
    ));
    cx += num_lbl_w;
    let start_edit = make_edit("1", ID_MR_START_EDIT, cx, y, num_edit_w, row_h);
    all_body_ctrls.push(start_edit);
    edit_ctrls.push(start_edit);
    cx += num_edit_w + gap * 2;

    all_body_ctrls.push(make_static("Step:", 0, cx, y + lbl_y_off, num_lbl_w, lbl_h));
    cx += num_lbl_w;
    let step_edit = make_edit("1", ID_MR_STEP_EDIT, cx, y, num_edit_w, row_h);
    all_body_ctrls.push(step_edit);
    edit_ctrls.push(step_edit);
    cx += num_edit_w + gap * 2;

    all_body_ctrls.push(make_static("Digits:", 0, cx, y + lbl_y_off, s(48), lbl_h));
    cx += s(48);
    let digits_edit = make_edit("2", ID_MR_DIGITS_EDIT, cx, y, num_edit_w, row_h);
    all_body_ctrls.push(digits_edit);
    edit_ctrls.push(digits_edit);
    y += row_h + s(12);

    // Footer buttons & status
    let btn_h = s(28).max(sf(26));
    let btn_y = ch - margin - btn_h;
    let ok_w = s(100);
    let cancel_w = s(84);
    let ok_x = cw - margin - ok_w;
    let cancel_x = ok_x - gap - cancel_w;
    let status_w = (cancel_x - margin - gap).max(s(120));

    let preview_h = (btn_y - s(10) - y).max(s(100));
    let preview_lv = unsafe {
        CreateWindowExW(
            Default::default(),
            WC_LISTVIEWW,
            PCWSTR::null(),
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WS_TABSTOP
                | WINDOW_STYLE(
                    LVS_REPORT
                        | LVS_OWNERDATA
                        | LVS_SINGLESEL
                        | LVS_SHOWSELALWAYS
                        | LVS_NOSORTHEADER,
                ),
            margin,
            y,
            inner_w,
            preview_h,
            Some(dlg),
            Some(HMENU(ID_MR_PREVIEW_LIST as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    all_body_ctrls.push(preview_lv);

    let status_lbl = make_static(
        "",
        ID_MR_STATUS,
        margin,
        btn_y + (btn_h - lbl_h) / 2,
        status_w,
        lbl_h,
    );
    all_body_ctrls.push(status_lbl);

    let txt_cancel = wide_z("Cancel");
    let cancel_btn = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_button.as_ptr()),
            PCWSTR(txt_cancel.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32),
            cancel_x,
            btn_y,
            cancel_w,
            btn_h,
            Some(dlg),
            Some(HMENU(IDCANCEL.0 as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    all_body_ctrls.push(cancel_btn);

    let txt_ok = wide_z("Rename");
    let ok_btn = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_button.as_ptr()),
            PCWSTR(txt_ok.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
            ok_x,
            btn_y,
            ok_w,
            btn_h,
            Some(dlg),
            Some(HMENU(IDOK.0 as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    all_body_ctrls.push(ok_btn);

    // Apply fonts, themes, and ListView columns.
    unsafe {
        if !title_lbl.0.is_null() {
            let _ = SendMessageW(
                title_lbl,
                WM_SETFONT,
                Some(WPARAM(title_font.0 as usize)),
                Some(LPARAM(0)),
            );
        }
        for &ctrl in &all_body_ctrls {
            if !ctrl.0.is_null() {
                let _ = SendMessageW(
                    ctrl,
                    WM_SETFONT,
                    Some(WPARAM(body_font.0 as usize)),
                    Some(LPARAM(0)),
                );
                if !hc {
                    apply_control_theme(ctrl, dark);
                }
            }
        }
        let h_pad = (s(5) & 0xFFFF) as isize;
        for &ed in &edit_ctrls {
            if !ed.0.is_null() {
                let _ = SendMessageW(
                    ed,
                    EM_SETMARGINS_MSG,
                    Some(WPARAM((EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize)),
                    Some(LPARAM((h_pad << 16) | h_pad)),
                );
            }
        }

        if !preview_lv.0.is_null() {
            let ex = (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize;
            let _ = SendMessageW(
                preview_lv,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(ex as usize)),
                Some(LPARAM(ex)),
            );
            let _ = SendMessageW(
                preview_lv,
                LVM_SETBKCOLOR_MSG,
                None,
                Some(LPARAM(palette.input_bg.0 as isize)),
            );
            let _ = SendMessageW(
                preview_lv,
                LVM_SETTEXTBKCOLOR_MSG,
                None,
                Some(LPARAM(palette.input_bg.0 as isize)),
            );
            let _ = SendMessageW(
                preview_lv,
                LVM_SETTEXTCOLOR_MSG,
                None,
                Some(LPARAM(palette.text.0 as isize)),
            );
            if !hc {
                let hdr_raw = SendMessageW(preview_lv, LVM_GETHEADER, None, None).0;
                if hdr_raw != 0 {
                    apply_control_theme(HWND(hdr_raw as *mut _), dark);
                }
            }

            let col0_w = (inner_w * 38 / 100).max(s(120));
            let col1_w = (inner_w * 38 / 100).max(s(120));
            let col2_w = (inner_w - col0_w - col1_w - s(22)).max(s(90));
            for (idx, (label, width)) in [
                ("Current Name", col0_w),
                ("New Name", col1_w),
                ("Status", col2_w),
            ]
            .into_iter()
            .enumerate()
            {
                let mut label_w = wide_z(label);
                let col = LVCOLUMNW {
                    mask: LVCF_FMT | LVCF_WIDTH | LVCF_TEXT | LVCF_SUBITEM,
                    fmt: LVCFMT_LEFT,
                    cx: width,
                    pszText: windows::core::PWSTR(label_w.as_mut_ptr()),
                    iSubItem: idx as i32,
                    ..Default::default()
                };
                let _ = SendMessageW(
                    preview_lv,
                    LVM_INSERTCOLUMNW,
                    Some(WPARAM(idx)),
                    Some(LPARAM(&col as *const LVCOLUMNW as isize)),
                );
            }
        }

        // Uncheck checkboxes explicitly (default state).
        for chk in [chk_regex, chk_ext, chk_counter] {
            if !chk.0.is_null() {
                let _ = SendMessageW(chk, BM_SETCHECK_MSG, Some(WPARAM(0)), Some(LPARAM(0)));
            }
        }
    }

    let state = MultiRenameDlgState {
        palette: *palette,
        paper_brush,
        input_brush,
        items,
        existing_names,
        find_edit,
        replace_edit,
        chk_regex,
        prefix_edit,
        suffix_edit,
        chk_ext,
        chk_counter,
        start_edit,
        step_edit,
        digits_edit,
        preview_lv,
        status_lbl,
        ok_btn,
        plan: RefCell::new(MultiRenamePlan::default()),
        disp_buf: RefCell::new(Vec::new()),
        accepted: Cell::new(false),
        done: Cell::new(false),
        suppress_updates: Cell::new(false),
    };
    recompute_and_refresh_preview(&state);

    unsafe {
        SetWindowLongPtrW(
            dlg,
            GWLP_USERDATA,
            &state as *const MultiRenameDlgState<'_> as isize,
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
        if !find_edit.0.is_null() {
            let _ = SetFocus(Some(find_edit));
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
        let plan = state.plan.borrow();
        if plan.can_apply() {
            Some(plan.rename_pairs())
        } else {
            None
        }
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

    fn file(name: &str) -> MultiRenameItem {
        MultiRenameItem {
            name: name.to_string(),
            is_dir: false,
        }
    }

    fn dir(name: &str) -> MultiRenameItem {
        MultiRenameItem {
            name: name.to_string(),
            is_dir: true,
        }
    }

    #[test]
    fn literal_find_replace_and_prefix_suffix_preserve_extension() {
        let items = vec![file("IMG_001.jpg"), file("IMG_002.jpg"), dir("IMG_dir.bak")];
        let existing: Vec<String> = items.iter().map(|i| i.name.clone()).collect();
        let spec = MultiRenameSpec {
            find: "img_".into(),
            replace: "Trip_".into(),
            prefix: "2026_".into(),
            suffix: "_final".into(),
            ..Default::default()
        };
        let plan = compute_multi_rename_plan(&items, &existing, &spec);
        assert!(plan.can_apply());
        assert_eq!(plan.changed_count, 3);
        assert_eq!(plan.error_count, 0);
        assert_eq!(plan.entries[0].new_name, "2026_Trip_001_final.jpg");
        assert_eq!(plan.entries[1].new_name, "2026_Trip_002_final.jpg");
        // Directory keeps full name as stem (even with a dot in its name).
        assert_eq!(plan.entries[2].new_name, "2026_Trip_dir.bak_final");
    }

    #[test]
    fn counter_append_and_token_placement() {
        let items = vec![file("a.png"), file("b.png"), file("c.png")];
        let existing: Vec<String> = items.iter().map(|i| i.name.clone()).collect();

        let spec_append = MultiRenameSpec {
            prefix: "shot_".into(),
            append_counter: true,
            counter_start: 10,
            counter_step: 5,
            counter_digits: 3,
            ..Default::default()
        };
        let plan = compute_multi_rename_plan(&items, &existing, &spec_append);
        assert!(plan.can_apply());
        assert_eq!(plan.entries[0].new_name, "shot_a010.png");
        assert_eq!(plan.entries[1].new_name, "shot_b015.png");
        assert_eq!(plan.entries[2].new_name, "shot_c020.png");

        // Explicit [N] token avoids double-appending counter.
        let spec_token = MultiRenameSpec {
            prefix: "[N]_".into(),
            append_counter: true,
            counter_start: 1,
            counter_step: 1,
            counter_digits: 2,
            ..Default::default()
        };
        let plan2 = compute_multi_rename_plan(&items, &existing, &spec_token);
        assert!(plan2.can_apply());
        assert_eq!(plan2.entries[0].new_name, "01_a.png");
        assert_eq!(plan2.entries[1].new_name, "02_b.png");
        assert_eq!(plan2.entries[2].new_name, "03_c.png");
    }

    #[test]
    fn regex_capture_and_invalid_regex_reporting() {
        let items = vec![file("track-01-intro.mp3"), file("track-02-main.mp3")];
        let existing: Vec<String> = items.iter().map(|i| i.name.clone()).collect();

        let spec = MultiRenameSpec {
            find: r"^track-(\d+)-(.+)$".into(),
            replace: "$2 [$1]".into(),
            use_regex: true,
            ..Default::default()
        };
        let plan = compute_multi_rename_plan(&items, &existing, &spec);
        assert!(plan.can_apply());
        assert_eq!(plan.entries[0].new_name, "intro [01].mp3");
        assert_eq!(plan.entries[1].new_name, "main [02].mp3");

        let bad_spec = MultiRenameSpec {
            find: "[unclosed".into(),
            use_regex: true,
            ..Default::default()
        };
        let bad_plan = compute_multi_rename_plan(&items, &existing, &bad_spec);
        assert!(bad_plan.regex_error.is_some());
        assert!(!bad_plan.can_apply());
    }

    #[test]
    fn detects_duplicates_invalid_names_and_existing_conflicts() {
        let items = vec![file("a.txt"), file("b.txt")];
        let existing = vec![
            "a.txt".to_string(),
            "b.txt".to_string(),
            "taken.txt".to_string(),
        ];

        // Duplicate target (both collapse to "same.txt").
        let dup_spec = MultiRenameSpec {
            find: r".+".into(),
            replace: "same".into(),
            use_regex: true,
            ..Default::default()
        };
        let dup_plan = compute_multi_rename_plan(&items, &existing, &dup_spec);
        assert!(!dup_plan.can_apply());
        assert_eq!(dup_plan.error_count, 2);

        // Invalid Windows filename character.
        let invalid_spec = MultiRenameSpec {
            prefix: "bad:name_".into(),
            ..Default::default()
        };
        let invalid_plan = compute_multi_rename_plan(&items, &existing, &invalid_spec);
        assert!(!invalid_plan.can_apply());
        assert_eq!(invalid_plan.error_count, 2);

        // Collision with unselected sibling in the same directory (case-insensitive).
        let conflict_spec = MultiRenameSpec {
            find: "a".into(),
            replace: "TAKEN".into(),
            ..Default::default()
        };
        let conflict_plan = compute_multi_rename_plan(&items, &existing, &conflict_spec);
        assert!(!conflict_plan.can_apply());
        assert_eq!(conflict_plan.error_count, 1);
        assert!(conflict_plan.entries[0].error.is_some());
        assert!(conflict_plan.entries[1].error.is_none());
    }

    #[test]
    fn case_only_and_chained_renames_are_valid_and_hopped_safely() {
        let items = vec![file("1.txt"), file("2.txt")];
        let existing = vec!["1.txt".to_string(), "2.txt".to_string()];
        // Shift 1 -> 2, 2 -> 3
        let spec = MultiRenameSpec {
            find: r".+".into(),
            replace: "[N]".into(),
            use_regex: true,
            counter_start: 2,
            counter_step: 1,
            counter_digits: 1,
            ..Default::default()
        };
        let plan = compute_multi_rename_plan(&items, &existing, &spec);
        assert!(plan.can_apply());
        let pairs = plan.rename_pairs();
        assert_eq!(
            pairs,
            vec![
                ("1.txt".to_string(), "2.txt".to_string()),
                ("2.txt".to_string(), "3.txt".to_string()),
            ]
        );
        let steps = plan_safe_rename_steps(&pairs);
        assert_eq!(steps.len(), 4);
        assert_eq!(steps[0].0, "1.txt");
        assert_eq!(steps[2].1, "2.txt");
        assert_eq!(steps[3].1, "3.txt");
    }

    #[test]
    fn batch_rename_rolls_back_temporary_hops_on_failure_and_reports_unresolved() {
        // 1. Real filesystem test: swap a.txt <-> b.txt, where b.txt is missing so step 2 fails
        //    after step 1 moved a.txt -> .__lc_mr_0_a.txt. Rollback must restore a.txt.
        let root = std::env::temp_dir().join(format!(
            "lc-mr-rollback-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), b"alpha").unwrap();
        let dir_wp = WidePath::from_os_str(root.as_os_str());
        let pairs = vec![
            ("a.txt".to_string(), "b.txt".to_string()),
            ("b.txt".to_string(), "a.txt".to_string()),
        ];
        let outcome = execute_batch_rename(&dir_wp, &pairs, None);
        match &outcome {
            BatchRenameOutcome::Failed {
                rolled_back,
                unresolved,
                ..
            } => {
                assert_eq!(*rolled_back, 1);
                assert!(unresolved.is_empty());
            }
            BatchRenameOutcome::Completed { .. } => panic!("expected failure"),
        }
        assert!(
            root.join("a.txt").exists(),
            "a.txt must be restored from temp hop"
        );
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"alpha");
        let leftovers: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".__lc_mr_"))
            .collect();
        assert!(leftovers.is_empty(), "no temp hop files should remain");
        let _ = std::fs::remove_dir_all(&root);

        // 2. Simulated rollback failure reports unresolved current -> original names.
        let sim_pairs = vec![
            ("1.txt".to_string(), "2.txt".to_string()),
            ("2.txt".to_string(), "3.txt".to_string()),
        ];
        let mut calls = 0usize;
        let sim_outcome = execute_batch_rename_with(&sim_pairs, &[None, None], |from, to, _| {
            calls += 1;
            match calls {
                1 => Ok(()),                                 // 1.txt -> .__lc_mr_0_1.txt succeeds
                2 => Err(format!("locked: {from} -> {to}")), // 2.txt hop fails
                3 => Err("rollback denied".to_string()),     // rollback of step 1 fails
                _ => unreachable!(),
            }
        });
        match &sim_outcome {
            BatchRenameOutcome::Failed {
                rolled_back,
                unresolved,
                ..
            } => {
                assert_eq!(*rolled_back, 0);
                assert_eq!(unresolved.len(), 1);
                assert_eq!(unresolved[0].0, ".__lc_mr_0_1.txt");
                assert_eq!(unresolved[0].1, "1.txt");
                let msg = sim_outcome.format_error().unwrap();
                assert!(msg.contains(".__lc_mr_0_1.txt"));
                assert!(msg.contains("1.txt"));
            }
            BatchRenameOutcome::Completed { .. } => panic!("expected failure"),
        }
    }
}
