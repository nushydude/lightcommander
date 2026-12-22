use crate::fs::drives::{DriveInfo, eject_allowed, this_pc_row_text};
use crate::fs::thumbs::{THUMB_EDGE, THUMB_SLOT_CAP, ThumbSlotTable};
use crate::jobs::{IconCache, JobRuntime};
use crate::model::entry::{
    EntryKey, FILE_ATTR_REPARSE_POINT, is_cloud_placeholder, is_name_surrogate_reparse,
};
use crate::model::location::{Location, WidePath};
use crate::model::sort::{SortColumn, SortDirection, SortSpec, natural_cmp_u16};
use crate::model::tab::CommittedView;
use crate::settings::FolderViewMode;
use crate::shell::columns::{
    BuiltinColumn, COL_DATE_MODIFIED, COL_FOLDER, COL_NAME, COL_SIZE, COL_TYPE, ColumnDescriptor,
    builtin_column_for_canonical, builtin_sort_column, format_file_attributes,
};
use crate::ui::theme::{ThemeKind, ThemeResources, apply_control_theme};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use windows::Win32::Foundation::{
    FILETIME, HINSTANCE, HWND, LPARAM, POINT, PROPERTYKEY, RECT, SIZE, SYSTEMTIME, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DT_CENTER, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW,
    ETO_OPAQUE, ExtTextOutW, FrameRect, GetDC, GetTextExtentPoint32W, HGDIOBJ, InflateRect,
    InvalidateRect, PatBlt, ReleaseDC, ScreenToClient, SelectObject, SetBkColor, SetBkMode,
    SetTextColor, TRANSPARENT, WHITENESS,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_SYSTEM, FileTimeToLocalFileTime,
};
use windows::Win32::System::Time::FileTimeToSystemTime;
use windows::Win32::UI::Controls::{
    CDDS_ITEMPOSTPAINT, CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDRF_DODEFAULT, CDRF_NEWFONT,
    CDRF_NOTIFYITEMDRAW, CDRF_NOTIFYPOSTPAINT, HDF_SORTDOWN, HDF_SORTUP, HDHITTESTINFO, HDI_FORMAT,
    HDITEMW, HDM_GETITEMCOUNT, HDM_HITTEST, HIMAGELIST, ILC_COLOR32, ILC_MASK, ImageList_Add,
    ImageList_Create, ImageList_Destroy, ImageList_Replace, LIST_VIEW_ITEM_STATE_FLAGS, LVCF_FMT,
    LVCF_SUBITEM, LVCF_TEXT, LVCF_WIDTH, LVCFMT_LEFT, LVCFMT_RIGHT, LVCOLUMNW, LVHITTESTINFO,
    LVIF_IMAGE, LVIF_STATE, LVIF_TEXT, LVIR_BOUNDS, LVIR_LABEL, LVIS_CUT, LVIS_FOCUSED,
    LVIS_SELECTED, LVITEMW, LVM_DELETECOLUMN, LVM_ENSUREVISIBLE, LVM_GETCOLUMNWIDTH,
    LVM_GETCOUNTPERPAGE, LVM_GETHEADER, LVM_GETITEMCOUNT, LVM_GETITEMRECT, LVM_GETITEMSTATE,
    LVM_GETNEXTITEM, LVM_GETTOPINDEX, LVM_HITTEST, LVM_INSERTCOLUMNW, LVM_REDRAWITEMS, LVM_SCROLL,
    LVM_SETCOLUMNW, LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETIMAGELIST,
    LVM_SETITEMCOUNT, LVM_SETITEMSTATE, LVNI_FOCUSED, LVNI_SELECTED, LVS_EX_DOUBLEBUFFER,
    LVS_EX_FULLROWSELECT, LVS_EX_HEADERDRAGDROP, LVS_OWNERDATA, LVS_REPORT, LVS_SHAREIMAGELISTS,
    LVS_SHOWSELALWAYS, LVSICF_NOINVALIDATEALL, LVSICF_NOSCROLL, LVSIL_NORMAL, LVSIL_SMALL,
    NMLVCACHEHINT, NMLVCUSTOMDRAW, NMLVDISPINFOW, NMLVFINDITEMW, NMLVODSTATECHANGE, WC_LISTVIEWW,
};
use windows::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SMALLICON, SHGFI_USEFILEATTRIBUTES,
    SHGetFileInfoW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DI_MASK, DI_NORMAL, DestroyIcon, DrawIconEx, GetClientRect, GetScrollInfo,
    GetWindowRect, HICON, SB_HORZ, SB_LEFT, SB_TOP, SB_VERT, SCROLLINFO, SIF_PAGE, SIF_POS,
    SendMessageW, WM_GETFONT, WM_HSCROLL, WM_SETFONT, WM_VSCROLL, WS_CHILD, WS_CLIPSIBLINGS,
    WS_TABSTOP, WS_VISIBLE,
};
use windows::core::PCWSTR;

pub const IDC_LISTVIEW: usize = 1001;
const LVM_SETVIEW: u32 = 4238;
const LVM_GETVIEW: u32 = 4239;
const LVM_SETICONSPACING: u32 = 4149;
const LV_VIEW_ICON: usize = 0;
const LV_VIEW_DETAILS: usize = 1;
const LV_VIEW_SMALLICON: usize = 2;
const LV_VIEW_LIST: usize = 3;

#[derive(Clone, Debug)]
pub enum ActiveColumnKind {
    Builtin(BuiltinColumn),
    Folder,
    ShellProp(Option<PROPERTYKEY>),
}

#[derive(Clone, Debug)]
pub struct ActiveColumn {
    pub canonical_name: String,
    pub title: String,
    pub right_align: bool,
    pub default_width_dip: i32,
    pub kind: ActiveColumnKind,
}

impl ActiveColumn {
    pub fn from_descriptor(desc: &ColumnDescriptor) -> Self {
        let kind = if let Some(b) = builtin_column_for_canonical(&desc.canonical_name) {
            ActiveColumnKind::Builtin(b)
        } else {
            ActiveColumnKind::ShellProp(desc.pkey)
        };
        Self {
            canonical_name: desc.canonical_name.clone(),
            title: desc.display_name.clone(),
            right_align: desc.right_align,
            default_width_dip: desc.default_width_dip,
            kind,
        }
    }

    pub fn virtual_folder() -> Self {
        Self {
            canonical_name: COL_FOLDER.to_string(),
            title: "Folder".to_string(),
            right_align: false,
            default_width_dip: 200,
            kind: ActiveColumnKind::Folder,
        }
    }
}

pub fn default_active_columns(show_folder_col: bool) -> Vec<ActiveColumn> {
    let mut cols = vec![
        ActiveColumn {
            canonical_name: COL_NAME.to_string(),
            title: "Name".to_string(),
            right_align: false,
            default_width_dip: 320,
            kind: ActiveColumnKind::Builtin(BuiltinColumn::Name),
        },
        ActiveColumn {
            canonical_name: COL_DATE_MODIFIED.to_string(),
            title: "Date modified".to_string(),
            right_align: false,
            default_width_dip: 190,
            kind: ActiveColumnKind::Builtin(BuiltinColumn::DateModified),
        },
        ActiveColumn {
            canonical_name: COL_TYPE.to_string(),
            title: "Type".to_string(),
            right_align: false,
            default_width_dip: 175,
            kind: ActiveColumnKind::Builtin(BuiltinColumn::Type),
        },
        ActiveColumn {
            canonical_name: COL_SIZE.to_string(),
            title: "Size".to_string(),
            right_align: true,
            default_width_dip: 110,
            kind: ActiveColumnKind::Builtin(BuiltinColumn::Size),
        },
    ];
    if show_folder_col {
        cols.push(ActiveColumn::virtual_folder());
    }
    cols
}

#[derive(Clone)]
struct CachedRowDisplay {
    cells: Vec<Vec<u16>>,
    icon_idx: i32,
}

pub struct ListViewController {
    pub hwnd: HWND,
    image_list: HIMAGELIST,
    large_image_list: HIMAGELIST,
    icon_indices: HashMap<String, i32>,
    folder_icon_idx: i32,
    file_icon_idx: i32,
    cell_cache: HashMap<usize, CachedRowDisplay>,
    cache_rev: u64,
    pub active_columns: Vec<ActiveColumn>,
    pub col_widths: Vec<i32>,
    pub visible_cols: Vec<bool>,
    headers_for_recycle: bool,
    pub row_height: i32,
    pub slot_w: i32,
    pub icon_size: i32,
    pub suppressing_sel_events: bool,
    view_mode: FolderViewMode,
    drives: Vec<DriveInfo>,
    eject_roots: HashMap<usize, WidePath>,
    thumb_slots: ThumbSlotTable,
    visible_hint: Option<(usize, usize)>,
    folder_sizes: HashMap<EntryKey, u64>,
    shell_prop_cache: HashMap<String, HashMap<String, String>>,
}

impl ListViewController {
    pub fn create(parent: HWND, hinst: HINSTANCE, row_height: i32, dpi: u32) -> Self {
        let class_w: Vec<u16> = unsafe { WC_LISTVIEWW.as_wide() }
            .iter()
            .copied()
            .chain(Some(0))
            .collect();
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(class_w.as_ptr()),
                PCWSTR::null(),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_TABSTOP
                    | WS_CLIPSIBLINGS
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                        LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS | LVS_SHAREIMAGELISTS,
                    ),
                0,
                0,
                100,
                100,
                Some(parent),
                Some(windows::Win32::UI::WindowsAndMessaging::HMENU(
                    IDC_LISTVIEW as *mut _,
                )),
                Some(hinst),
                None,
            )
            .expect("CreateWindowExW ListView")
        };

        unsafe {
            let ex_style = LVS_EX_DOUBLEBUFFER | LVS_EX_FULLROWSELECT | LVS_EX_HEADERDRAGDROP;
            SendMessageW(
                hwnd,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(ex_style as usize)),
                Some(LPARAM(ex_style as isize)),
            );
        }

        let default_cols = default_active_columns(false);
        let mut ctrl = Self {
            hwnd,
            image_list: HIMAGELIST::default(),
            large_image_list: HIMAGELIST::default(),
            icon_indices: HashMap::new(),
            folder_icon_idx: 0,
            file_icon_idx: 1,
            cell_cache: HashMap::with_capacity(256),
            cache_rev: 0,
            active_columns: default_cols,
            col_widths: vec![320, 190, 175, 110],
            visible_cols: vec![true, true, true, true],
            headers_for_recycle: false,
            row_height,
            slot_w: 18,
            icon_size: 16,
            suppressing_sel_events: false,
            view_mode: FolderViewMode::Detailed,
            drives: Vec::new(),
            eject_roots: HashMap::new(),
            thumb_slots: ThumbSlotTable::new(THUMB_SLOT_CAP, 2),
            visible_hint: None,
            folder_sizes: HashMap::new(),
            shell_prop_cache: HashMap::new(),
        };

        ctrl.insert_columns(dpi);
        ctrl.rebuild_image_list(row_height, dpi);
        ctrl
    }

    fn insert_columns(&mut self, dpi: u32) {
        let scale = |dip: i32| -> i32 { (dip * dpi as i32) / 96 };
        self.col_widths.clear();
        self.visible_cols.clear();
        for (idx, spec) in self.active_columns.iter().enumerate() {
            let width = scale(spec.default_width_dip);
            let fmt = if spec.right_align {
                LVCFMT_RIGHT
            } else {
                LVCFMT_LEFT
            };
            let mut title_w: Vec<u16> = spec.title.encode_utf16().chain(Some(0)).collect();
            let col = LVCOLUMNW {
                mask: LVCF_FMT | LVCF_WIDTH | LVCF_TEXT | LVCF_SUBITEM,
                fmt,
                cx: width,
                pszText: windows::core::PWSTR(title_w.as_mut_ptr()),
                iSubItem: idx as i32,
                ..Default::default()
            };
            unsafe {
                SendMessageW(
                    self.hwnd,
                    LVM_INSERTCOLUMNW,
                    Some(WPARAM(idx)),
                    Some(LPARAM(&col as *const _ as isize)),
                );
            }
            self.col_widths.push(width);
            self.visible_cols.push(width > 0);
        }
    }

    pub fn header_hwnd(&self) -> Option<HWND> {
        let raw = unsafe { SendMessageW(self.hwnd, LVM_GETHEADER, None, None).0 };
        if raw == 0 {
            None
        } else {
            Some(HWND(raw as *mut _))
        }
    }

    pub fn hit_test_header_column(&self, screen_pt: POINT) -> Option<usize> {
        let hdr = self.header_hwnd()?;
        let mut pt = screen_pt;
        unsafe {
            let _ = ScreenToClient(hdr, &mut pt);
        }
        let mut hti = HDHITTESTINFO {
            pt,
            ..Default::default()
        };
        let idx = unsafe {
            SendMessageW(
                hdr,
                HDM_HITTEST,
                None,
                Some(LPARAM(&mut hti as *mut _ as isize)),
            )
            .0 as i32
        };
        if idx >= 0 && (idx as usize) < self.active_columns.len() {
            Some(idx as usize)
        } else {
            None
        }
    }

    pub fn column_at(&self, col_idx: usize) -> Option<&ActiveColumn> {
        self.active_columns.get(col_idx)
    }

    pub fn column_sort_at(&self, col_idx: usize) -> Option<SortColumn> {
        let col = self.active_columns.get(col_idx)?;
        match col.kind {
            ActiveColumnKind::Builtin(b) => Some(builtin_sort_column(b)),
            ActiveColumnKind::Folder => Some(SortColumn::Folder),
            ActiveColumnKind::ShellProp(_) => None,
        }
    }

    pub fn has_active_shell_prop_columns(&self) -> bool {
        self.active_columns
            .iter()
            .any(|c| matches!(c.kind, ActiveColumnKind::ShellProp(Some(_))))
    }

    pub fn active_shell_prop_keys(&self) -> Vec<(String, PROPERTYKEY)> {
        self.active_columns
            .iter()
            .filter_map(|c| match c.kind {
                ActiveColumnKind::ShellProp(Some(pkey)) => Some((c.canonical_name.clone(), pkey)),
                _ => None,
            })
            .collect()
    }

    pub fn has_shell_props_for_key(&self, row_cache_key: &str, needed_cols: &[String]) -> bool {
        let Some(entry_map) = self.shell_prop_cache.get(row_cache_key) else {
            return false;
        };
        needed_cols
            .iter()
            .all(|c| entry_map.keys().any(|k| k.eq_ignore_ascii_case(c.as_str())))
    }

    pub fn install_shell_props(
        &mut self,
        row_cache_key: &str,
        values: Vec<(String, String)>,
    ) -> bool {
        if self.shell_prop_cache.len() > 2048 {
            self.shell_prop_cache.clear();
        }
        let slot = self
            .shell_prop_cache
            .entry(row_cache_key.to_string())
            .or_default();
        let mut changed = false;
        for (k, v) in values {
            let key = k.to_ascii_lowercase();
            match slot.entry(key) {
                std::collections::hash_map::Entry::Occupied(mut e) => {
                    if e.get() != &v {
                        e.insert(v);
                        changed = true;
                    }
                }
                std::collections::hash_map::Entry::Vacant(e) => {
                    // The row was drawn blank until now, so a first value is a change too.
                    changed |= !v.is_empty();
                    e.insert(v);
                }
            }
        }
        if changed {
            self.cell_cache.clear();
        }
        changed
    }

    pub fn rebuild_columns(&mut self, cols: Vec<ActiveColumn>, dpi: u32, is_recycle_bin: bool) {
        let mut next_cols = if cols.is_empty() {
            default_active_columns(false)
        } else {
            cols
        };
        for col in &mut next_cols {
            match col.kind {
                ActiveColumnKind::Builtin(BuiltinColumn::DateModified) => {
                    col.title = if is_recycle_bin {
                        "Date deleted".to_string()
                    } else {
                        "Date modified".to_string()
                    };
                }
                ActiveColumnKind::Folder => {
                    col.title = if is_recycle_bin {
                        "Original location".to_string()
                    } else {
                        "Folder".to_string()
                    };
                }
                _ => {}
            }
        }
        self.headers_for_recycle = is_recycle_bin;

        let old_count = self
            .header_hwnd()
            .map(|h| unsafe { SendMessageW(h, HDM_GETITEMCOUNT, None, None).0.max(0) as usize })
            .unwrap_or(self.active_columns.len());
        for idx in (1..old_count).rev() {
            unsafe {
                SendMessageW(self.hwnd, LVM_DELETECOLUMN, Some(WPARAM(idx)), None);
            }
        }

        let scale = |dip: i32| -> i32 { (dip * dpi as i32) / 96 };
        if let Some(first) = next_cols.first() {
            let mut title_w: Vec<u16> = first.title.encode_utf16().chain(Some(0)).collect();
            let col0 = LVCOLUMNW {
                mask: LVCF_FMT | LVCF_TEXT | LVCF_SUBITEM,
                fmt: if first.right_align {
                    LVCFMT_RIGHT
                } else {
                    LVCFMT_LEFT
                },
                pszText: windows::core::PWSTR(title_w.as_mut_ptr()),
                iSubItem: 0,
                ..Default::default()
            };
            unsafe {
                SendMessageW(
                    self.hwnd,
                    LVM_SETCOLUMNW,
                    Some(WPARAM(0)),
                    Some(LPARAM(&col0 as *const _ as isize)),
                );
            }
        }
        for (idx, spec) in next_cols.iter().enumerate().skip(1) {
            let width = scale(spec.default_width_dip);
            let mut title_w: Vec<u16> = spec.title.encode_utf16().chain(Some(0)).collect();
            let col = LVCOLUMNW {
                mask: LVCF_FMT | LVCF_WIDTH | LVCF_TEXT | LVCF_SUBITEM,
                fmt: if spec.right_align {
                    LVCFMT_RIGHT
                } else {
                    LVCFMT_LEFT
                },
                cx: width,
                pszText: windows::core::PWSTR(title_w.as_mut_ptr()),
                iSubItem: idx as i32,
                ..Default::default()
            };
            unsafe {
                SendMessageW(
                    self.hwnd,
                    LVM_INSERTCOLUMNW,
                    Some(WPARAM(idx)),
                    Some(LPARAM(&col as *const _ as isize)),
                );
            }
        }

        self.col_widths = next_cols
            .iter()
            .map(|c| scale(c.default_width_dip))
            .collect();
        self.visible_cols = vec![true; next_cols.len()];
        self.active_columns = next_cols;
        self.cell_cache.clear();
    }

    pub fn rebuild_image_list(&mut self, row_height: i32, dpi: u32) {
        let (slot_w, slot_h, icon_size) = compute_image_list_geometry(row_height, dpi);
        self.icon_size = icon_size;
        self.slot_w = slot_w;
        self.row_height = slot_h;
        let new_il = unsafe { ImageList_Create(slot_w, slot_h, ILC_COLOR32 | ILC_MASK, 32, 64) };
        if new_il.is_invalid() {
            return;
        }

        // 0: generic folder, 1: generic file
        let folder_idx = add_generic_icon(
            new_il,
            "folder",
            FILE_ATTRIBUTE_DIRECTORY.0,
            dpi,
            slot_w,
            slot_h,
            icon_size,
        );
        let file_idx = add_generic_icon(
            new_il,
            "file",
            FILE_ATTRIBUTE_NORMAL.0,
            dpi,
            slot_w,
            slot_h,
            icon_size,
        );

        unsafe {
            SendMessageW(
                self.hwnd,
                LVM_SETIMAGELIST,
                Some(WPARAM(LVSIL_SMALL as usize)),
                Some(LPARAM(new_il.0)),
            );
            if !self.image_list.is_invalid() {
                let _ = ImageList_Destroy(Some(self.image_list));
            }
        }
        self.image_list = new_il;
        self.folder_icon_idx = folder_idx.max(0);
        self.file_icon_idx = file_idx.max(0);
        self.icon_indices.clear();
        self.cell_cache.clear();
    }

    pub fn register_resolved_icon(&mut self, ext_key: &str, icon: HICON) -> Option<i32> {
        if self.image_list.is_invalid() || icon.0.is_null() {
            return None;
        }
        if let Some(&idx) = self.icon_indices.get(ext_key) {
            return Some(idx);
        }
        let idx = self.add_icon(ext_key, icon)?;
        self.cell_cache.clear();
        Some(idx)
    }

    /// Image list index for an icon the icon cache already holds. `rebuild_image_list`
    /// drops every index while the cache keeps the icons, and nothing requests a cached
    /// icon again, so it has to be added back here.
    fn cached_icon_index(&mut self, key: &str, icon: HICON, fallback: i32) -> i32 {
        if let Some(&idx) = self.icon_indices.get(key) {
            return idx;
        }
        self.add_icon(key, icon).unwrap_or(fallback)
    }

    fn add_icon(&mut self, key: &str, icon: HICON) -> Option<i32> {
        if self.icon_indices.len() >= 1024 {
            return None;
        }
        let idx = add_centered_icon(
            self.image_list,
            icon,
            self.slot_w,
            self.row_height,
            self.icon_size,
        );
        if idx < 0 {
            return None;
        }
        self.icon_indices.insert(key.to_string(), idx);
        Some(idx)
    }

    pub fn apply_theme(&self, theme: &ThemeResources) {
        if theme.palette.kind != ThemeKind::HighContrast {
            let dark = theme.palette.kind == ThemeKind::Dark;
            apply_control_theme(self.hwnd, dark);
            let hdr_raw = unsafe { SendMessageW(self.hwnd, LVM_GETHEADER, None, None).0 };
            if hdr_raw != 0 {
                apply_control_theme(HWND(hdr_raw as *mut _), dark);
            }
        }
        unsafe {
            SendMessageW(
                self.hwnd,
                WM_SETFONT,
                Some(WPARAM(theme.font_body.0 as usize)),
                Some(LPARAM(1)),
            );
            // LVM_SETBKCOLOR (0x1001), LVM_SETTEXTBKCOLOR (0x1026), LVM_SETTEXTCOLOR (0x1024)
            SendMessageW(
                self.hwnd,
                0x1001,
                Some(WPARAM(0)),
                Some(LPARAM(theme.palette.page.0 as isize)),
            );
            SendMessageW(
                self.hwnd,
                0x1026,
                Some(WPARAM(0)),
                Some(LPARAM(theme.palette.page.0 as isize)),
            );
            SendMessageW(
                self.hwnd,
                0x1024,
                Some(WPARAM(0)),
                Some(LPARAM(theme.palette.text.0 as isize)),
            );
        }
    }

    pub fn compute_column_layout_dynamic(
        &mut self,
        total_width_px: i32,
        dip_width: i32,
        dpi: u32,
        saved_widths: &BTreeMap<String, i32>,
        legacy_widths: Option<[i32; 4]>,
    ) -> Vec<i32> {
        let count = self.active_columns.len().max(1);
        if self.view_mode == FolderViewMode::List {
            let list_w = compute_list_column_width(total_width_px, dpi);
            self.visible_cols = vec![false; count];
            self.visible_cols[0] = true;
            self.col_widths = vec![0; count];
            self.col_widths[0] = list_w;
            return self.col_widths.clone();
        }
        let scale = |dip: i32| -> i32 { (dip * dpi as i32) / 96 };
        let lookup_saved = |canonical: &str| -> Option<i32> {
            if let Some((_, &w)) = saved_widths
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(canonical))
                && w > 0
            {
                return Some(w);
            }
            if let Some(leg) = legacy_widths {
                match builtin_column_for_canonical(canonical) {
                    Some(BuiltinColumn::Name) => return Some(leg[0]),
                    Some(BuiltinColumn::DateModified) => return Some(leg[1]),
                    Some(BuiltinColumn::Type) => return Some(leg[2]),
                    Some(BuiltinColumn::Size) => return Some(leg[3]),
                    _ => {}
                }
            }
            None
        };

        let is_classic_set = self.active_columns.iter().all(|c| {
            matches!(
                c.kind,
                ActiveColumnKind::Builtin(
                    BuiltinColumn::Name
                        | BuiltinColumn::DateModified
                        | BuiltinColumn::Type
                        | BuiltinColumn::Size
                ) | ActiveColumnKind::Folder
            )
        });
        let has_folder_col = self
            .active_columns
            .iter()
            .any(|c| matches!(c.kind, ActiveColumnKind::Folder));

        if is_classic_set {
            let show_type = dip_width >= if has_folder_col { 820 } else { 680 };
            let show_size = dip_width >= if has_folder_col { 640 } else { 560 };
            let show_date = dip_width >= if has_folder_col { 520 } else { 480 };
            let mut widths = Vec::with_capacity(count);
            let mut vis = Vec::with_capacity(count);
            let mut other_px = 0i32;

            for col in &self.active_columns {
                let (is_vis, w_px) = match col.kind {
                    ActiveColumnKind::Builtin(BuiltinColumn::Name) => (true, 0),
                    ActiveColumnKind::Builtin(BuiltinColumn::DateModified) => {
                        let w = if show_date {
                            scale(
                                lookup_saved(&col.canonical_name)
                                    .unwrap_or(170)
                                    .clamp(60, 480),
                            )
                        } else {
                            0
                        };
                        (show_date, w)
                    }
                    ActiveColumnKind::Builtin(BuiltinColumn::Type) => {
                        let w = if show_type {
                            scale(
                                lookup_saved(&col.canonical_name)
                                    .unwrap_or(155)
                                    .clamp(60, 480),
                            )
                        } else {
                            0
                        };
                        (show_type, w)
                    }
                    ActiveColumnKind::Builtin(BuiltinColumn::Size) => {
                        let w = if show_size {
                            scale(
                                lookup_saved(&col.canonical_name)
                                    .unwrap_or(95)
                                    .clamp(50, 320),
                            )
                        } else {
                            0
                        };
                        (show_size, w)
                    }
                    ActiveColumnKind::Folder => {
                        let fw = if let Some(sw) = lookup_saved(&col.canonical_name) {
                            scale(sw.clamp(60, 600))
                        } else if dip_width >= 480 {
                            scale(200)
                        } else {
                            scale(120)
                        };
                        (true, fw)
                    }
                    _ => (true, scale(col.default_width_dip)),
                };
                other_px += w_px;
                widths.push(w_px);
                vis.push(is_vis);
            }

            let scroll_reserve = scale(22);
            let auto_name_w = (total_width_px - other_px - scroll_reserve).max(scale(160));
            let name_w = if let Some(sn) = lookup_saved(COL_NAME)
                && !has_folder_col
                && sn >= 80
            {
                scale(sn.clamp(80, 1200))
            } else {
                auto_name_w
            };
            widths[0] = name_w;
            self.visible_cols = vis;
            self.col_widths = widths.clone();
            return widths;
        }

        let mut widths = Vec::with_capacity(count);
        let mut vis = Vec::with_capacity(count);
        let mut other_px = 0i32;
        for (idx, col) in self.active_columns.iter().enumerate() {
            let dip_w = lookup_saved(&col.canonical_name)
                .unwrap_or(col.default_width_dip)
                .clamp(50, 1200);
            let w_px = if idx == 0 { 0 } else { scale(dip_w) };
            other_px += w_px;
            widths.push(w_px);
            vis.push(true);
        }
        let scroll_reserve = scale(22);
        let auto_name_w =
            (total_width_px - other_px - scroll_reserve).clamp(scale(160), scale(420));
        let name_w = if let Some(sn) = lookup_saved(COL_NAME)
            && !has_folder_col
            && sn >= 80
        {
            scale(sn.clamp(80, 1200))
        } else {
            auto_name_w
        };
        widths[0] = name_w;
        self.visible_cols = vis;
        self.col_widths = widths.clone();
        widths
    }

    pub fn current_column_widths_map(&self, dpi: u32) -> (BTreeMap<String, i32>, [i32; 4]) {
        let dpi_i = (dpi as i32).max(96);
        let to_dip = |px: i32| ((px * 96 + dpi_i / 2) / dpi_i).max(40);
        let mut map = BTreeMap::new();
        let mut legacy = [320, 170, 155, 95];
        for (idx, col) in self.active_columns.iter().enumerate() {
            let px = unsafe {
                SendMessageW(self.hwnd, LVM_GETCOLUMNWIDTH, Some(WPARAM(idx)), None).0 as i32
            };
            let is_vis = self.visible_cols.get(idx).copied().unwrap_or(true);
            let fallback_px = self.col_widths.get(idx).copied().unwrap_or(0);
            let dip = if is_vis && px > 0 {
                to_dip(px)
            } else if fallback_px > 0 {
                to_dip(fallback_px)
            } else {
                col.default_width_dip
            };
            map.insert(col.canonical_name.clone(), dip);
            match col.kind {
                ActiveColumnKind::Builtin(BuiltinColumn::Name) => legacy[0] = dip,
                ActiveColumnKind::Builtin(BuiltinColumn::DateModified) => legacy[1] = dip,
                ActiveColumnKind::Builtin(BuiltinColumn::Type) => legacy[2] = dip,
                ActiveColumnKind::Builtin(BuiltinColumn::Size) => legacy[3] = dip,
                _ => {}
            }
        }
        (map, legacy)
    }

    pub fn auto_size_column_dip(&self, col_idx: usize, total_rows: usize, dpi: u32) -> Option<i32> {
        let col = self.active_columns.get(col_idx)?;
        let dpi_i = (dpi as i32).max(96);
        let scale = |dip: i32| -> i32 { (dip * dpi_i) / 96 };
        let to_dip = |px: i32| ((px * 96 + dpi_i / 2) / dpi_i).clamp(60, 600);

        let hdc = unsafe { GetDC(Some(self.hwnd)) };
        if hdc.is_invalid() {
            return Some(col.default_width_dip.clamp(60, 600));
        }
        let font_raw = unsafe { SendMessageW(self.hwnd, WM_GETFONT, None, None).0 };
        let old_font = if font_raw != 0 {
            unsafe { SelectObject(hdc, HGDIOBJ(font_raw as *mut _)) }
        } else {
            HGDIOBJ::default()
        };

        let measure_u16 = |slice: &[u16]| -> i32 {
            let slice = slice.strip_suffix(&[0]).unwrap_or(slice);
            if slice.is_empty() {
                return 0;
            }
            let mut sz = SIZE::default();
            if unsafe { GetTextExtentPoint32W(hdc, slice, &mut sz) }.as_bool() {
                sz.cx
            } else {
                0
            }
        };

        let hdr_u16: Vec<u16> = col.title.encode_utf16().collect();
        let mut max_text_px = measure_u16(&hdr_u16) + scale(18);
        let range = self.visible_row_end(total_rows);
        for row in range {
            if let Some(cached) = self.cell_cache.get(&row)
                && let Some(cell) = cached.cells.get(col_idx)
            {
                max_text_px = max_text_px.max(measure_u16(cell));
            }
        }
        if !old_font.is_invalid() {
            unsafe {
                SelectObject(hdc, old_font);
            }
        }
        unsafe {
            let _ = ReleaseDC(Some(self.hwnd), hdc);
        }

        let extra_px = if col_idx == 0 {
            self.slot_w + scale(22)
        } else {
            scale(20)
        };
        Some(to_dip(max_text_px + extra_px))
    }

    pub fn auto_size_all_columns_dip(&self, total_rows: usize, dpi: u32) -> Vec<(String, i32)> {
        self.active_columns
            .iter()
            .enumerate()
            .filter_map(|(idx, col)| {
                let w = self.auto_size_column_dip(idx, total_rows, dpi)?;
                Some((col.canonical_name.clone(), w))
            })
            .collect()
    }

    pub fn set_folder_sizes(&mut self, sizes: HashMap<EntryKey, u64>) {
        self.folder_sizes = sizes;
        self.cell_cache.clear();
    }

    pub fn upsert_folder_size(&mut self, key: EntryKey, bytes: u64) {
        self.folder_sizes.insert(key, bytes);
        self.cell_cache.clear();
    }

    pub fn clear_folder_sizes(&mut self) {
        if !self.folder_sizes.is_empty() {
            self.folder_sizes.clear();
            self.cell_cache.clear();
        }
    }

    pub fn sync_column_headers(&mut self, is_recycle_bin: bool) {
        if self.headers_for_recycle == is_recycle_bin {
            return;
        }
        self.headers_for_recycle = is_recycle_bin;
        for (idx, col) in self.active_columns.iter_mut().enumerate() {
            let new_title = match col.kind {
                ActiveColumnKind::Builtin(BuiltinColumn::DateModified) => {
                    if is_recycle_bin {
                        "Date deleted"
                    } else {
                        "Date modified"
                    }
                }
                ActiveColumnKind::Folder => {
                    if is_recycle_bin {
                        "Original location"
                    } else {
                        "Folder"
                    }
                }
                _ => continue,
            };
            col.title = new_title.to_string();
            let mut title_w: Vec<u16> = new_title.encode_utf16().chain(Some(0)).collect();
            let lvcol = LVCOLUMNW {
                mask: LVCF_TEXT,
                pszText: windows::core::PWSTR(title_w.as_mut_ptr()),
                ..Default::default()
            };
            unsafe {
                SendMessageW(
                    self.hwnd,
                    LVM_SETCOLUMNW,
                    Some(WPARAM(idx)),
                    Some(LPARAM(&lvcol as *const _ as isize)),
                );
            }
        }
    }

    pub fn invalidate_cache(&mut self, rev: u64) {
        self.cache_rev = rev;
        self.cell_cache.clear();
        self.eject_roots.clear();
        self.visible_hint = None;
    }

    pub fn set_drives(&mut self, drives: Vec<DriveInfo>) {
        self.drives = drives;
        self.invalidate_cache(self.cache_rev.wrapping_add(1));
    }

    pub fn set_view_mode(&mut self, mode: FolderViewMode, dpi: u32) {
        if mode == FolderViewMode::Thumbnails {
            self.ensure_large_image_list();
        }
        let view = match mode {
            FolderViewMode::Thumbnails => LV_VIEW_ICON,
            FolderViewMode::Detailed => LV_VIEW_DETAILS,
            FolderViewMode::SmallIcons => LV_VIEW_SMALLICON,
            FolderViewMode::List => LV_VIEW_LIST,
        };
        unsafe {
            SendMessageW(self.hwnd, LVM_SETVIEW, Some(WPARAM(view)), Some(LPARAM(0)));
            let spacing: isize = if mode == FolderViewMode::Thumbnails {
                let scale = |dip: i32| -> i32 { (dip * dpi as i32) / 96 };
                let gap_x = (THUMB_EDGE as i32) + scale(44);
                let gap_y = (THUMB_EDGE as i32) + scale(58);
                (gap_x as isize & 0xFFFF) | ((gap_y as isize) << 16)
            } else {
                -1
            };
            SendMessageW(self.hwnd, LVM_SETICONSPACING, None, Some(LPARAM(spacing)));
            if mode == FolderViewMode::List {
                let scale = |dip: i32| -> i32 { (dip * dpi as i32) / 96 };
                let list_w = compute_list_column_width(self.col_widths[0].max(scale(260)), dpi);
                SendMessageW(
                    self.hwnd,
                    LVM_SETCOLUMNWIDTH,
                    Some(WPARAM(0)),
                    Some(LPARAM(list_w as isize)),
                );
            }
        }
        self.view_mode = mode;
        self.invalidate_cache(self.cache_rev.wrapping_add(1));
    }

    pub fn visible_row_end(&self, total: usize) -> std::ops::Range<usize> {
        if total == 0 {
            return 0..0;
        }
        if matches!(
            self.view_mode,
            FolderViewMode::Thumbnails | FolderViewMode::SmallIcons
        ) {
            if let Some((from, to)) = self.visible_hint {
                return from.min(total)..(to.saturating_add(17)).min(total);
            }
            return 0..total.min(96);
        }
        let top = self.top_visible_row().min(total.saturating_sub(1));
        let page = unsafe { SendMessageW(self.hwnd, LVM_GETCOUNTPERPAGE, None, None).0 };
        let page = if page <= 0 { 16 } else { page as usize };
        let end = (top + page + 1).min(total);
        top..end
    }

    pub fn has_thumbnail(&mut self, key: &str) -> bool {
        self.thumb_slots.lookup(key).is_some()
    }

    pub fn install_thumbnail(&mut self, key: &str, width: u32, height: u32, pixels: &[u8]) -> bool {
        let edge = THUMB_EDGE;
        if width == 0
            || height == 0
            || width > edge
            || height > edge
            || pixels.len() != (width as usize) * (height as usize) * 4
        {
            return false;
        }
        self.ensure_large_image_list();
        if self.large_image_list.is_invalid() {
            return false;
        }
        let Some(bitmap) = thumbnail_dib(edge as i32, width, height, pixels) else {
            return false;
        };
        let index = self.thumb_slots.insert(key.to_string());
        unsafe {
            let _ = ImageList_Replace(self.large_image_list, index, bitmap, None);
            let _ = DeleteObject(bitmap.into());
        }
        self.cell_cache.clear();
        true
    }

    pub fn eject_root_at_point(&self, x: i32, y: i32) -> Option<WidePath> {
        let mut ht = LVHITTESTINFO {
            pt: POINT { x, y },
            ..Default::default()
        };
        let hit = unsafe {
            SendMessageW(
                self.hwnd,
                LVM_HITTEST,
                None,
                Some(LPARAM(&mut ht as *mut _ as isize)),
            )
            .0
        };
        if hit < 0 {
            return None;
        }
        let row = hit as usize;
        let root = self.eject_roots.get(&row)?.clone();
        let rc = self.row_rect(row)?;
        let button = eject_button_rect(&rc, self.col_widths[0], self.view_mode);
        if x >= button.left && x < button.right && y >= button.top && y < button.bottom {
            Some(root)
        } else {
            None
        }
    }

    pub fn label_rect(&self, row: usize) -> Option<RECT> {
        let mut rc = RECT {
            left: LVIR_LABEL as i32,
            ..Default::default()
        };
        let ok = unsafe {
            SendMessageW(
                self.hwnd,
                LVM_GETITEMRECT,
                Some(WPARAM(row)),
                Some(LPARAM(&mut rc as *mut _ as isize)),
            )
            .0
        };
        if ok == 0 { None } else { Some(rc) }
    }

    fn row_rect(&self, row: usize) -> Option<RECT> {
        item_bounds_rect(self.hwnd, row)
    }

    fn ensure_large_image_list(&mut self) {
        if !self.large_image_list.is_invalid() {
            return;
        }
        let edge = THUMB_EDGE as i32;
        let il =
            unsafe { ImageList_Create(edge, edge, ILC_COLOR32, (THUMB_SLOT_CAP + 2) as i32, 0) };
        if il.is_invalid() {
            return;
        }
        let folder_idx = add_generic_icon(
            il,
            "folder",
            FILE_ATTRIBUTE_DIRECTORY.0,
            192,
            edge,
            edge,
            64,
        );
        if folder_idx < 0
            && let Some(blank) = thumbnail_dib(edge, 1, 1, &[0, 0, 0, 0])
        {
            unsafe {
                let _ = ImageList_Add(il, blank, None);
                let _ = DeleteObject(blank.into());
            }
        }
        let file_idx = add_generic_icon(il, "file", FILE_ATTRIBUTE_NORMAL.0, 192, edge, edge, 64);
        if file_idx < 0
            && let Some(blank) = thumbnail_dib(edge, 1, 1, &[0, 0, 0, 0])
        {
            unsafe {
                let _ = ImageList_Add(il, blank, None);
                let _ = DeleteObject(blank.into());
            }
        }
        if let Some(blank) = thumbnail_dib(edge, 1, 1, &[0, 0, 0, 0]) {
            for _ in 0..THUMB_SLOT_CAP {
                unsafe {
                    let _ = ImageList_Add(il, blank, None);
                }
            }
            unsafe {
                let _ = DeleteObject(blank.into());
            }
        }
        unsafe {
            SendMessageW(
                self.hwnd,
                LVM_SETIMAGELIST,
                Some(WPARAM(LVSIL_NORMAL as usize)),
                Some(LPARAM(il.0)),
            );
        }
        self.large_image_list = il;
    }

    pub fn focused_row(&self) -> Option<usize> {
        let idx = unsafe {
            SendMessageW(
                self.hwnd,
                LVM_GETNEXTITEM,
                Some(WPARAM(usize::MAX)),
                Some(LPARAM(LVNI_FOCUSED as isize)),
            )
            .0
        };
        if idx >= 0 { Some(idx as usize) } else { None }
    }

    pub fn top_visible_row(&self) -> usize {
        let idx = unsafe { SendMessageW(self.hwnd, LVM_GETTOPINDEX, None, None).0 };
        idx.max(0) as usize
    }

    pub fn top_visible_row_for_count(&self, total: usize) -> usize {
        if total == 0 {
            return 0;
        }
        match self.view_mode {
            FolderViewMode::Detailed | FolderViewMode::List => {
                self.top_visible_row().min(total - 1)
            }
            FolderViewMode::SmallIcons | FolderViewMode::Thumbnails => {
                let mut si = SCROLLINFO {
                    cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
                    fMask: SIF_POS,
                    ..Default::default()
                };
                if unsafe { GetScrollInfo(self.hwnd, SB_VERT, &mut si) }.is_ok() && si.nPos <= 0 {
                    return 0;
                }
                let mut lo = 0usize;
                let mut hi = total;
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let Some(rc) = self.row_rect(mid) else {
                        return self
                            .visible_hint
                            .map(|(from, _)| from.min(total - 1))
                            .unwrap_or(0);
                    };
                    if rc.bottom > 0 {
                        hi = mid;
                    } else {
                        lo = mid + 1;
                    }
                }
                lo.min(total - 1)
            }
        }
    }

    pub fn is_row_visible(&self, row: usize) -> bool {
        let mut client = RECT::default();
        if unsafe { GetClientRect(self.hwnd, &mut client) }.is_err() {
            return false;
        }
        let Some(rc) = self.row_rect(row) else {
            return false;
        };
        let viewport_top = if self.view_mode == FolderViewMode::Detailed {
            let hdr_raw = unsafe { SendMessageW(self.hwnd, LVM_GETHEADER, None, None).0 };
            let hdr_h = if hdr_raw != 0 {
                let mut hdr_rc = RECT::default();
                if unsafe { GetWindowRect(HWND(hdr_raw as *mut _), &mut hdr_rc) }.is_ok() {
                    (hdr_rc.bottom - hdr_rc.top).max(0)
                } else {
                    0
                }
            } else {
                0
            };
            client.top + hdr_h
        } else {
            client.top
        };
        let vert_vis = rc.bottom > viewport_top && rc.top < client.bottom;
        if self.view_mode == FolderViewMode::List {
            vert_vis && rc.right > client.left && rc.left < client.right
        } else {
            vert_vis
        }
    }

    pub fn count_per_page(&self) -> usize {
        let page = unsafe { SendMessageW(self.hwnd, LVM_GETCOUNTPERPAGE, None, None).0 };
        if page <= 0 { 16 } else { page as usize }
    }

    pub fn is_scrolled_down(&self, total_items: usize) -> bool {
        if total_items == 0 {
            return false;
        }
        match self.view_mode {
            FolderViewMode::Detailed => {
                self.top_visible_row() >= scroll_top_threshold(self.count_per_page())
            }
            FolderViewMode::List => self.top_visible_row() > 0,
            FolderViewMode::SmallIcons | FolderViewMode::Thumbnails => {
                let mut si = SCROLLINFO {
                    cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
                    fMask: SIF_POS | SIF_PAGE,
                    ..Default::default()
                };
                if unsafe { GetScrollInfo(self.hwnd, SB_VERT, &mut si) }.is_ok() {
                    let threshold = (si.nPage as i32 / 2).clamp(60, 240);
                    si.nPos >= threshold
                } else {
                    self.visible_hint.is_some_and(|(from, _)| from >= 12)
                }
            }
        }
    }

    pub fn scroll_to_top(&mut self) {
        if self.view_mode == FolderViewMode::List {
            reset_listview_scroll_origin(self.hwnd);
            self.visible_hint = None;
            return;
        }
        unsafe {
            SendMessageW(
                self.hwnd,
                LVM_ENSUREVISIBLE,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            );
        }
        if matches!(
            self.view_mode,
            FolderViewMode::SmallIcons | FolderViewMode::Thumbnails
        ) {
            let mut si = SCROLLINFO {
                cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
                fMask: SIF_POS,
                ..Default::default()
            };
            if unsafe { GetScrollInfo(self.hwnd, SB_VERT, &mut si) }.is_ok() && si.nPos > 0 {
                unsafe {
                    SendMessageW(
                        self.hwnd,
                        LVM_SCROLL,
                        Some(WPARAM(0)),
                        Some(LPARAM(-si.nPos as isize)),
                    );
                }
            }
        }
        self.visible_hint = None;
    }

    pub fn read_selected_rows_into_model(&self, view: &mut CommittedView) {
        view.selected_keys.clear();
        let mut cur: isize = -1;
        loop {
            cur = unsafe {
                SendMessageW(
                    self.hwnd,
                    LVM_GETNEXTITEM,
                    Some(WPARAM(cur as usize)),
                    Some(LPARAM(LVNI_SELECTED as isize)),
                )
                .0
            };
            if cur < 0 {
                break;
            }
            if let Some(entry_idx) = view.entry_index_at_row(cur as usize) {
                view.selected_keys
                    .insert(view.snapshot.entry_key(entry_idx));
            }
        }
        let focused_row = self.focused_row();
        view.focused_key = focused_row
            .and_then(|r| view.entry_index_at_row(r))
            .map(|e| view.snapshot.entry_key(e));
        let top = self.top_visible_row_for_count(view.ordered_indices.len());
        view.top_anchor_key = view
            .entry_index_at_row(top)
            .map(|e| view.snapshot.entry_key(e));
        view.keep_focused_visible = focused_row.is_some_and(|r| self.is_row_visible(r));
    }

    pub fn handle_od_state_changed(&self, nm: &NMLVODSTATECHANGE, view: &mut CommittedView) {
        if self.suppressing_sel_events {
            return;
        }
        let from = nm.iFrom.max(0) as usize;
        let to = (nm.iTo.max(0) as usize).min(view.ordered_indices.len().saturating_sub(1));
        let selected_now = (nm.uNewState.0 & LVIS_SELECTED.0) != 0;
        let was_selected = (nm.uOldState.0 & LVIS_SELECTED.0) != 0;
        if selected_now != was_selected && from <= to && !view.ordered_indices.is_empty() {
            for row in from..=to {
                if let Some(ei) = view.entry_index_at_row(row) {
                    let key = view.snapshot.entry_key(ei);
                    if selected_now {
                        view.selected_keys.insert(key);
                    } else {
                        view.selected_keys.remove(&key);
                    }
                }
            }
        }
        view.focused_key = self
            .focused_row()
            .and_then(|r| view.entry_index_at_row(r))
            .map(|e| view.snapshot.entry_key(e));
    }

    pub fn handle_cache_hint(
        &mut self,
        hint: &NMLVCACHEHINT,
        view: &CommittedView,
        icon_cache: &IconCache,
        jobs: &JobRuntime,
        dpi: u32,
    ) {
        let from = hint.iFrom.max(0) as usize;
        let to = (hint.iTo.max(0) as usize).min(view.ordered_indices.len().saturating_sub(1));
        if view.ordered_indices.is_empty() || from > to {
            return;
        }
        self.visible_hint = Some((from, to));
        if self.cell_cache.len() > 512 {
            self.cell_cache.clear();
        }
        for row in from..=to {
            self.ensure_row_cached(row, view, icon_cache, jobs, dpi);
        }
    }

    pub fn handle_get_disp_info(
        &mut self,
        disp: &mut NMLVDISPINFOW,
        view: &CommittedView,
        icon_cache: &IconCache,
        jobs: &JobRuntime,
        dpi: u32,
    ) {
        let row = disp.item.iItem;
        if row < 0 {
            return;
        }
        let row_idx = row as usize;
        if row_idx >= view.ordered_indices.len() {
            return;
        }

        if self.cell_cache.len() > 512 {
            self.cell_cache.clear();
        }
        self.ensure_row_cached(row_idx, view, icon_cache, jobs, dpi);
        let Some(cached) = self.cell_cache.get(&row_idx) else {
            return;
        };

        let mask = disp.item.mask;
        if (mask & LVIF_IMAGE) != Default::default() && disp.item.iSubItem == 0 {
            disp.item.iImage = cached.icon_idx;
        }
        if (mask & LVIF_STATE) != Default::default()
            && disp.item.iSubItem == 0
            && let Some(ei) = view.entry_index_at_row(row_idx)
            && view.snapshot.entries[ei].is_hidden()
        {
            disp.item.state.0 |= LVIS_CUT.0;
            disp.item.stateMask.0 |= LVIS_CUT.0;
        }
        if (mask & LVIF_TEXT) != Default::default() && !disp.item.pszText.is_null() {
            let sub = disp.item.iSubItem;
            if sub < 0 {
                return;
            }
            let Some(src) = cached.cells.get(sub as usize) else {
                return;
            };
            let max_chars = disp.item.cchTextMax.max(0) as usize;
            if max_chars > 0 {
                let copy_len = src.len().min(max_chars);
                unsafe {
                    std::ptr::copy_nonoverlapping(src.as_ptr(), disp.item.pszText.0, copy_len);
                    *disp.item.pszText.0.add(copy_len.min(max_chars - 1)) = 0;
                }
            }
        }
    }

    pub fn handle_od_find_item(&self, find: &NMLVFINDITEMW, view: &CommittedView) -> isize {
        let total = view.ordered_indices.len();
        if total == 0 {
            return -1;
        }
        let psz = find.lvfi.psz;
        if psz.is_null() {
            return -1;
        }
        let prefix = unsafe { psz.as_wide() };
        if prefix.is_empty() {
            return -1;
        }
        let start = (find.iStart.max(0) as usize) % total;
        for offset in 0..total {
            let row = (start + offset) % total;
            let ei = view.ordered_indices[row] as usize;
            let name = view.snapshot.name_slice(ei);
            if starts_with_icase_u16(name, prefix) {
                return row as isize;
            }
        }
        -1
    }

    pub fn handle_custom_draw(
        &self,
        cd: &mut NMLVCUSTOMDRAW,
        theme: &ThemeResources,
        cut_paths: &HashSet<Vec<u16>>,
        view: Option<&CommittedView>,
        list_has_focus: bool,
    ) -> isize {
        let stage = cd.nmcd.dwDrawStage;
        if stage == CDDS_PREPAINT {
            return CDRF_NOTIFYITEMDRAW as isize;
        }
        if stage == CDDS_ITEMPREPAINT {
            let row = cd.nmcd.dwItemSpec;
            let state = unsafe {
                SendMessageW(
                    self.hwnd,
                    LVM_GETITEMSTATE,
                    Some(WPARAM(row)),
                    Some(LPARAM((LVIS_SELECTED.0 | LVIS_FOCUSED.0) as isize)),
                )
                .0 as u32
            };
            let is_selected = (state & LVIS_SELECTED.0) != 0;
            let (is_cut, is_hidden) = if let Some(v) = view
                && let Some(ei) = v.entry_index_at_row(row)
            {
                let cut = if !cut_paths.is_empty() && matches!(v.location, Location::FsPath(_)) {
                    let full_z = v.snapshot.entry_full_path(ei).to_wide_z();
                    cut_paths.contains(&full_z)
                } else {
                    false
                };
                let hidden = v.snapshot.entries[ei].is_hidden();
                (cut, hidden)
            } else {
                (false, false)
            };

            if is_selected {
                cd.clrTextBk = if list_has_focus {
                    theme.palette.selection
                } else {
                    theme.palette.inactive_selection
                };
                cd.clrText = theme.palette.on_highlight(if is_cut || is_hidden {
                    theme.palette.secondary
                } else {
                    theme.palette.text
                });
            } else {
                cd.clrTextBk = theme.palette.page;
                cd.clrText = if is_cut {
                    theme.palette.disabled
                } else if is_hidden {
                    theme.palette.secondary
                } else {
                    theme.palette.text
                };
            }
            return (CDRF_NEWFONT | CDRF_NOTIFYPOSTPAINT) as isize;
        }
        if stage == CDDS_ITEMPOSTPAINT {
            let row = cd.nmcd.dwItemSpec;
            let state = unsafe {
                SendMessageW(
                    self.hwnd,
                    LVM_GETITEMSTATE,
                    Some(WPARAM(row)),
                    Some(LPARAM((LVIS_FOCUSED.0 | LVIS_SELECTED.0) as isize)),
                )
                .0 as u32
            };
            let is_focused = (state & LVIS_FOCUSED.0) != 0;
            let is_selected = (state & LVIS_SELECTED.0) != 0;
            if is_focused && list_has_focus {
                let mut rc = cd.nmcd.rc;
                let brush = if is_selected {
                    if theme.palette.is_high_contrast() {
                        // At the very edge the frame would merge with the page.
                        let _ = unsafe { InflateRect(&mut rc, -2, -2) };
                    }
                    theme.brush_focus_on_highlight
                } else {
                    theme.brush_focus
                };
                if rc.right > rc.left && rc.bottom > rc.top {
                    unsafe {
                        let _ = FrameRect(cd.nmcd.hdc, &rc, brush);
                    }
                }
            }
            if self.eject_roots.contains_key(&row) {
                let rc = cd.nmcd.rc;
                let button = eject_button_rect(&rc, self.col_widths[0], self.view_mode);
                if button.right > button.left + 8 && button.bottom > button.top + 8 {
                    let bg_color = if is_selected {
                        if list_has_focus {
                            theme.palette.selection
                        } else {
                            theme.palette.inactive_selection
                        }
                    } else {
                        theme.palette.page
                    };
                    unsafe {
                        SetBkColor(cd.nmcd.hdc, bg_color);
                        let _ = ExtTextOutW(
                            cd.nmcd.hdc,
                            0,
                            0,
                            ETO_OPAQUE,
                            Some(&button),
                            PCWSTR::null(),
                            0,
                            None,
                        );
                        let old = SelectObject(cd.nmcd.hdc, HGDIOBJ(theme.font_icon.0));
                        let glyph_color = if is_selected {
                            theme.palette.on_highlight(theme.palette.warm_accent)
                        } else {
                            theme.palette.warm_accent
                        };
                        SetTextColor(cd.nmcd.hdc, glyph_color);
                        SetBkMode(cd.nmcd.hdc, TRANSPARENT);
                        let mut buf = [0xE8FBu16];
                        let mut text_rc = button;
                        let _ = DrawTextW(
                            cd.nmcd.hdc,
                            &mut buf,
                            &mut text_rc,
                            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                        );
                        if !old.is_invalid() {
                            SelectObject(cd.nmcd.hdc, old);
                        }
                    }
                }
            }
            return CDRF_DODEFAULT as isize;
        }
        CDRF_DODEFAULT as isize
    }

    fn ensure_row_cached(
        &mut self,
        row: usize,
        view: &CommittedView,
        icon_cache: &IconCache,
        jobs: &JobRuntime,
        dpi: u32,
    ) {
        if self.cell_cache.contains_key(&row) {
            return;
        }
        let Some(&ei) = view.ordered_indices.get(row) else {
            return;
        };
        let ei = ei as usize;
        let rec = &view.snapshot.entries[ei];
        let name_u16 = view.snapshot.name_slice(ei);
        let is_this_pc = matches!(view.location, Location::ThisPc);

        let mut name_z = Vec::with_capacity(name_u16.len() + 1);
        let mut this_pc_kind: Option<String> = None;
        let mut this_pc_space: Option<String> = None;
        let mut eject_root = None;
        if is_this_pc && name_u16.len() >= 2 && name_u16[1] == b':' as u16 {
            let letter = (name_u16[0] as u8 as char).to_ascii_uppercase();
            let space_in_name = self.view_mode != FolderViewMode::Detailed;
            let drive = self.drives.iter().find(|drive| drive.letter() == letter);
            let (name, kind, space) = if let Some(drive) = drive {
                if eject_allowed(drive) {
                    eject_root = Some(drive.root.clone());
                }
                this_pc_row_text(
                    drive.letter(),
                    drive.drive_type,
                    &drive.volume_name,
                    drive.free_bytes,
                    drive.total_bytes,
                    space_in_name,
                )
            } else {
                this_pc_row_text(letter, rec.reparse_tag, "", None, None, space_in_name)
            };
            name_z.extend(name.encode_utf16());
            this_pc_kind = Some(kind);
            this_pc_space = Some(space);
        } else {
            name_z.extend_from_slice(name_u16);
        }
        name_z.push(0);

        let date_z = if rec.modified_ft == 0 {
            vec![0]
        } else {
            format_filetime_local_z(rec.modified_ft)
        };

        let (type_z, icon_idx) = if is_this_pc {
            let drive_str = String::from_utf16_lossy(name_u16);
            let drive_root = if drive_str.ends_with('\\') {
                drive_str.clone()
            } else {
                format!("{drive_str}\\")
            };
            let cache_key = format!("path:{}", drive_root.to_ascii_lowercase());
            if let Some((tname, hicon)) = icon_cache.get(&cache_key, dpi) {
                let icon_i = self.cached_icon_index(&cache_key, hicon, self.folder_icon_idx);
                let t = if tname.is_empty() {
                    "Local Disk"
                } else {
                    tname
                };
                (
                    t.encode_utf16().chain(Some(0)).collect::<Vec<u16>>(),
                    icon_i,
                )
            } else {
                jobs.request_icon_path(&cache_key, &drive_root, true, dpi);
                (
                    "Local Disk\0".encode_utf16().collect(),
                    self.folder_icon_idx,
                )
            }
        } else if rec.is_dir() {
            let is_custom_dir =
                (rec.attrs & (FILE_ATTRIBUTE_READONLY.0 | FILE_ATTRIBUTE_SYSTEM.0)) != 0;
            if is_custom_dir && matches!(view.location, Location::FsPath(_)) {
                let full_path = view.snapshot.entry_full_path(ei).to_string_lossy();
                let cache_key = format!("path:{}", full_path.to_ascii_lowercase());
                if let Some((tname, hicon)) = icon_cache.get(&cache_key, dpi) {
                    let icon_i = self.cached_icon_index(&cache_key, hicon, self.folder_icon_idx);
                    (tname.encode_utf16().chain(Some(0)).collect(), icon_i)
                } else {
                    jobs.request_icon_path(&cache_key, &full_path, true, dpi);
                    (
                        "File folder\0".encode_utf16().collect(),
                        self.folder_icon_idx,
                    )
                }
            } else if let Some((tname, hicon)) = icon_cache.get("<DIR>", dpi) {
                let icon_i = self.cached_icon_index("<DIR>", hicon, self.folder_icon_idx);
                (tname.encode_utf16().chain(Some(0)).collect(), icon_i)
            } else {
                jobs.request_icon_type("<DIR>", true, dpi);
                (
                    "File folder\0".encode_utf16().collect(),
                    self.folder_icon_idx,
                )
            }
        } else {
            let ext_u16 = view.snapshot.ext_slice(ei);
            let ext_lower = String::from_utf16_lossy(ext_u16).to_ascii_lowercase();
            let (lookup_key, real_path) = if is_per_file_icon_ext(&ext_lower)
                && matches!(view.location, Location::FsPath(_))
            {
                let full_path = view.snapshot.entry_full_path(ei).to_string_lossy();
                (
                    format!("path:{}", full_path.to_ascii_lowercase()),
                    Some(full_path),
                )
            } else {
                (ext_lower.clone(), None)
            };
            if let Some((tname, hicon)) = icon_cache.get(&lookup_key, dpi) {
                let icon_i = self.cached_icon_index(&lookup_key, hicon, self.file_icon_idx);
                (tname.encode_utf16().chain(Some(0)).collect(), icon_i)
            } else {
                if let Some(full_path) = real_path {
                    jobs.request_icon_path(&lookup_key, &full_path, false, dpi);
                } else {
                    jobs.request_icon_type(&lookup_key, false, dpi);
                }
                let fallback_type = if ext_lower.is_empty() {
                    "File".to_string()
                } else {
                    format!(
                        "{} File",
                        ext_lower.trim_start_matches('.').to_ascii_uppercase()
                    )
                };
                (
                    fallback_type.encode_utf16().chain(Some(0)).collect(),
                    self.file_icon_idx,
                )
            }
        };

        let size_z = if let Some(space) = this_pc_space {
            if space.is_empty() {
                vec![0]
            } else {
                space.encode_utf16().chain(Some(0)).collect()
            }
        } else if rec.is_dir() {
            let key = view.snapshot.entry_key(ei);
            if let Some(&bytes) = self.folder_sizes.get(&key) {
                format_size_kb_z(bytes)
            } else {
                vec![0]
            }
        } else {
            format_size_kb_z(rec.size)
        };
        let is_surrogate = (rec.attrs & FILE_ATTR_REPARSE_POINT) != 0
            && is_name_surrogate_reparse(rec.reparse_tag);
        let type_z = if let Some(kind) = this_pc_kind {
            kind.encode_utf16().chain(Some(0)).collect()
        } else if is_surrogate {
            let lbl = if rec.is_dir() {
                "Folder link"
            } else {
                "Symbolic link"
            };
            lbl.encode_utf16().chain(Some(0)).collect()
        } else if is_cloud_placeholder(rec.attrs) {
            let base = String::from_utf16_lossy(type_z.strip_suffix(&[0]).unwrap_or(&type_z));
            format!("{base} (Cloud)")
                .encode_utf16()
                .chain(Some(0))
                .collect()
        } else {
            type_z
        };
        let icon_idx = if self.view_mode == FolderViewMode::Thumbnails {
            let key = thumb_cache_key(view, ei);
            if let Some(idx) = self.thumb_slots.lookup(&key) {
                idx
            } else if rec.is_dir() || is_this_pc {
                0
            } else {
                1
            }
        } else {
            icon_idx
        };
        if let Some(root) = eject_root {
            self.eject_roots.insert(row, root);
        } else {
            self.eject_roots.remove(&row);
        };

        let rel_u16 = view.snapshot.entry_rel_dir(ei);
        let mut folder_z = Vec::with_capacity(rel_u16.len() + 1);
        folder_z.extend_from_slice(rel_u16);
        folder_z.push(0);

        let needs_created = self.active_columns.iter().any(|c| {
            matches!(
                c.kind,
                ActiveColumnKind::Builtin(BuiltinColumn::DateCreated)
            )
        });
        let needs_accessed = self.active_columns.iter().any(|c| {
            matches!(
                c.kind,
                ActiveColumnKind::Builtin(BuiltinColumn::DateAccessed)
            )
        });
        let needs_attrs = self
            .active_columns
            .iter()
            .any(|c| matches!(c.kind, ActiveColumnKind::Builtin(BuiltinColumn::Attributes)));
        let needs_ext = self
            .active_columns
            .iter()
            .any(|c| matches!(c.kind, ActiveColumnKind::Builtin(BuiltinColumn::Extension)));

        let created_z = if needs_created {
            let ft = view.snapshot.entry_created_ft(ei);
            if ft == 0 {
                vec![0]
            } else {
                format_filetime_local_z(ft)
            }
        } else {
            Vec::new()
        };
        let accessed_z = if needs_accessed {
            let ft = view.snapshot.entry_accessed_ft(ei);
            if ft == 0 {
                vec![0]
            } else {
                format_filetime_local_z(ft)
            }
        } else {
            Vec::new()
        };
        let attrs_z = if needs_attrs && !is_this_pc {
            format_file_attributes(rec.attrs)
                .encode_utf16()
                .chain(Some(0))
                .collect()
        } else {
            vec![0]
        };
        let ext_z = if needs_ext && !is_this_pc && !rec.is_dir() {
            let ext_u16 = view.snapshot.ext_slice(ei);
            if ext_u16.is_empty() {
                vec![0]
            } else {
                let mut v = Vec::with_capacity(ext_u16.len() + 1);
                v.extend_from_slice(ext_u16);
                v.push(0);
                v
            }
        } else {
            vec![0]
        };

        let row_prop_key = if self.has_active_shell_prop_columns() {
            Some(thumb_cache_key(view, ei))
        } else {
            None
        };
        let row_prop_map = row_prop_key
            .as_deref()
            .and_then(|k| self.shell_prop_cache.get(k));

        let mut cells = Vec::with_capacity(self.active_columns.len());
        for col in &self.active_columns {
            let cell = match &col.kind {
                ActiveColumnKind::Builtin(BuiltinColumn::Name) => name_z.clone(),
                ActiveColumnKind::Builtin(BuiltinColumn::DateModified) => date_z.clone(),
                ActiveColumnKind::Builtin(BuiltinColumn::Type) => type_z.clone(),
                ActiveColumnKind::Builtin(BuiltinColumn::Size) => size_z.clone(),
                ActiveColumnKind::Builtin(BuiltinColumn::DateCreated) => created_z.clone(),
                ActiveColumnKind::Builtin(BuiltinColumn::DateAccessed) => accessed_z.clone(),
                ActiveColumnKind::Builtin(BuiltinColumn::Attributes) => attrs_z.clone(),
                ActiveColumnKind::Builtin(BuiltinColumn::Extension) => ext_z.clone(),
                ActiveColumnKind::Folder => folder_z.clone(),
                ActiveColumnKind::ShellProp(_) => {
                    if let Some(m) = row_prop_map
                        && let Some(val) = m.get(&col.canonical_name.to_ascii_lowercase())
                        && !val.is_empty()
                    {
                        val.encode_utf16().chain(Some(0)).collect()
                    } else {
                        vec![0]
                    }
                }
            };
            cells.push(cell);
        }

        self.cell_cache
            .insert(row, CachedRowDisplay { cells, icon_idx });
    }
}

impl Drop for ListViewController {
    fn drop(&mut self) {
        if !self.image_list.is_invalid() {
            unsafe {
                let _ = ImageList_Destroy(Some(self.image_list));
            }
        }
        if !self.large_image_list.is_invalid() {
            unsafe {
                let _ = ImageList_Destroy(Some(self.large_image_list));
            }
        }
    }
}

/// Whether the running shell property batch still serves the visible rows. A new batch
/// cancels it, so it is left to finish unless rows it was asked for were scrolled away.
pub fn shell_prop_batch_is_current(pending: &HashSet<String>, missing: &HashSet<String>) -> bool {
    !pending.is_empty() && pending.is_subset(missing)
}

pub fn thumb_cache_key(view: &CommittedView, entry_index: usize) -> String {
    let rec = &view.snapshot.entries[entry_index];
    format!(
        "{}|{}|{}",
        view.snapshot
            .entry_full_path(entry_index)
            .to_string_lossy()
            .to_ascii_lowercase(),
        rec.modified_ft,
        rec.size
    )
}

pub(crate) fn eject_button_rect(item: &RECT, name_col_w: i32, mode: FolderViewMode) -> RECT {
    let size = 18;
    let right = if mode == FolderViewMode::Detailed {
        (item.left + name_col_w).min(item.right) - 4
    } else {
        item.right - 2
    };
    let top = if mode == FolderViewMode::Thumbnails {
        item.top + 2
    } else {
        item.top + ((item.bottom - item.top) - size).max(0) / 2
    };
    RECT {
        left: right - size,
        top,
        right,
        bottom: top + size,
    }
}

pub(crate) fn compute_thumbnail_frame(edge: i32, width: u32, height: u32) -> (usize, usize) {
    let e = edge.max(1) as u32;
    let x0 = ((e.saturating_sub(width)) / 2) as usize;
    let y0 = e.saturating_sub(height).saturating_sub(2) as usize;
    (x0, y0)
}

fn thumbnail_dib(
    edge: i32,
    width: u32,
    height: u32,
    pixels: &[u8],
) -> Option<windows::Win32::Graphics::Gdi::HBITMAP> {
    if edge <= 0 || width == 0 || height == 0 || width as i32 > edge || height as i32 > edge {
        return None;
    }
    let screen_dc = unsafe { GetDC(None) };
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: edge,
            biHeight: -edge,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    let Ok(bitmap) =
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
    if bitmap.is_invalid() || bits.is_null() {
        unsafe {
            let _ = DeleteObject(bitmap.into());
        }
        return None;
    }
    let stride = edge as usize * 4;
    let dest = unsafe { std::slice::from_raw_parts_mut(bits.cast::<u8>(), stride * edge as usize) };
    dest.fill(0);
    let (x0, y0) = compute_thumbnail_frame(edge, width, height);
    for y in 0..height as usize {
        let src_off = y * width as usize * 4;
        let dst_off = (y0 + y) * stride + x0 * 4;
        let src = &pixels[src_off..src_off + width as usize * 4];
        dest[dst_off..dst_off + src.len()].copy_from_slice(src);
    }
    if width >= 4 && height >= 4 {
        let w = width as usize;
        let h = height as usize;
        for y in 0..h {
            for x in 0..w {
                if x == 0 || x + 1 == w || y == 0 || y + 1 == h {
                    let off = (y0 + y) * stride + (x0 + x) * 4;
                    dest[off] = 158;
                    dest[off + 1] = 158;
                    dest[off + 2] = 158;
                    dest[off + 3] = 255;
                }
            }
        }
    }
    Some(bitmap)
}

pub fn compute_image_list_geometry(row_height: i32, dpi: u32) -> (i32, i32, i32) {
    let icon_size = ((16 * dpi as i32) / 96).max(16);
    let slot_w = icon_size + ((4 * dpi as i32) / 96).max(2);
    let slot_h = row_height.max(icon_size);
    (slot_w, slot_h, icon_size)
}

pub fn is_per_file_icon_ext(ext_lower: &str) -> bool {
    matches!(
        ext_lower,
        ".exe" | ".lnk" | ".ico" | ".cur" | ".ani" | ".msi" | ".scr" | ".url"
    )
}

pub(crate) fn add_centered_icon(
    il: HIMAGELIST,
    icon: HICON,
    slot_w: i32,
    slot_h: i32,
    icon_size: i32,
) -> i32 {
    if il.is_invalid() || icon.0.is_null() || slot_w <= 0 || slot_h <= 0 || icon_size <= 0 {
        return -1;
    }
    let screen_dc = unsafe { GetDC(None) };
    let color_dc = unsafe { CreateCompatibleDC(Some(screen_dc)) };
    let mask_dc = unsafe { CreateCompatibleDC(Some(screen_dc)) };

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: slot_w,
            biHeight: -slot_h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    let hbm_color =
        unsafe { CreateDIBSection(Some(screen_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) };
    let hbm_mask = unsafe { CreateBitmap(slot_w, slot_h, 1, 1, None) };

    let mut idx = -1;
    if let Ok(color_bmp) = hbm_color
        && !color_bmp.is_invalid()
        && !hbm_mask.is_invalid()
    {
        if !bits.is_null() {
            unsafe {
                std::ptr::write_bytes(bits as *mut u8, 0, (slot_w * slot_h * 4) as usize);
            }
        }
        let x_off = (slot_w - icon_size) / 2;
        let y_off = (slot_h - icon_size) / 2;
        let old_color = unsafe { SelectObject(color_dc, color_bmp.into()) };
        let old_mask = unsafe { SelectObject(mask_dc, hbm_mask.into()) };
        unsafe {
            let _ = DrawIconEx(
                color_dc, x_off, y_off, icon, icon_size, icon_size, 0, None, DI_NORMAL,
            );
            let _ = PatBlt(mask_dc, 0, 0, slot_w, slot_h, WHITENESS);
            let _ = DrawIconEx(
                mask_dc, x_off, y_off, icon, icon_size, icon_size, 0, None, DI_MASK,
            );
            SelectObject(color_dc, old_color);
            SelectObject(mask_dc, old_mask);
            idx = ImageList_Add(il, color_bmp, Some(hbm_mask));
            let _ = DeleteObject(color_bmp.into());
        }
    } else if let Ok(color_bmp) = hbm_color
        && !color_bmp.is_invalid()
    {
        unsafe {
            let _ = DeleteObject(color_bmp.into());
        }
    }

    unsafe {
        if !hbm_mask.is_invalid() {
            let _ = DeleteObject(hbm_mask.into());
        }
        let _ = DeleteDC(color_dc);
        let _ = DeleteDC(mask_dc);
        ReleaseDC(None, screen_dc);
    }
    idx
}

pub(crate) fn add_generic_icon(
    il: HIMAGELIST,
    name: &str,
    attrs: u32,
    dpi: u32,
    slot_w: i32,
    slot_h: i32,
    icon_size: i32,
) -> i32 {
    let mut sfi = SHFILEINFOW::default();
    let w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let size_flag = if dpi >= 144 {
        SHGFI_LARGEICON
    } else {
        SHGFI_SMALLICON
    };
    let res = unsafe {
        SHGetFileInfoW(
            PCWSTR(w.as_ptr()),
            windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(attrs),
            Some(&mut sfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_USEFILEATTRIBUTES | SHGFI_ICON | size_flag,
        )
    };
    if res != 0 && !sfi.hIcon.0.is_null() {
        let idx = add_centered_icon(il, sfi.hIcon, slot_w, slot_h, icon_size);
        unsafe {
            let _ = DestroyIcon(sfi.hIcon);
        }
        idx
    } else {
        -1
    }
}

fn starts_with_icase_u16(hay: &[u16], prefix: &[u16]) -> bool {
    if hay.len() < prefix.len() {
        return false;
    }
    let _ = natural_cmp_u16;
    hay[..prefix.len()]
        .iter()
        .zip(prefix.iter())
        .all(|(&a, &b)| {
            if a < 128 && b < 128 {
                (a as u8).eq_ignore_ascii_case(&(b as u8))
            } else {
                a == b
            }
        })
}

fn format_size_kb_z(bytes: u64) -> Vec<u16> {
    let kb = if bytes == 0 { 0 } else { bytes.div_ceil(1024) };
    let s = format_thousands(kb);
    let full = format!("{s} KB");
    full.encode_utf16().chain(Some(0)).collect()
}

pub fn format_thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (idx, ch) in digits.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

pub fn format_total_size_human(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.2} GB", b / GB)
    }
}

fn format_filetime_local_z(ft_u64: u64) -> Vec<u16> {
    let ft = FILETIME {
        dwLowDateTime: (ft_u64 & 0xFFFF_FFFF) as u32,
        dwHighDateTime: (ft_u64 >> 32) as u32,
    };
    let mut local_ft = FILETIME::default();
    let mut st = SYSTEMTIME::default();
    unsafe {
        if FileTimeToLocalFileTime(&ft, &mut local_ft).is_err()
            || FileTimeToSystemTime(&local_ft, &mut st).is_err()
        {
            return vec![0];
        }
    }
    let (hour12, ampm) = if st.wHour == 0 {
        (12, "am")
    } else if st.wHour < 12 {
        (st.wHour, "am")
    } else if st.wHour == 12 {
        (12, "pm")
    } else {
        (st.wHour - 12, "pm")
    };
    let s = format!(
        "{:02}/{:02}/{:04}  {}:{:02} {}",
        st.wDay, st.wMonth, st.wYear, hour12, st.wMinute, ampm
    );
    s.encode_utf16().chain(Some(0)).collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SelectionSyncPlan {
    pub select_all: bool,
    pub selected_rows: Vec<usize>,
    pub focused_row: Option<usize>,
    pub top_anchor_row: Option<usize>,
    pub ensure_visible_row: Option<usize>,
}

pub fn build_selection_sync_plan(view: &CommittedView) -> SelectionSyncPlan {
    let total = view.ordered_indices.len();
    let mut selected_rows = Vec::new();
    let mut selected_count = 0usize;
    let mut focused_row: Option<usize> = None;
    let mut anchor_row: Option<usize> = None;
    let maybe_all = total > 0 && view.selected_keys.len() >= total;
    for (row_idx, &entry_idx) in view.ordered_indices.iter().enumerate() {
        let idx = entry_idx as usize;
        if view.snapshot.is_idx_in_key_set(idx, &view.selected_keys) {
            selected_count += 1;
            if !maybe_all {
                selected_rows.push(row_idx);
            }
        }
        if focused_row.is_none()
            && let Some(ref fk) = view.focused_key
            && view.snapshot.entry_key_matches(idx, fk)
        {
            focused_row = Some(row_idx);
        }
        if anchor_row.is_none()
            && let Some(ref ak) = view.top_anchor_key
            && view.snapshot.entry_key_matches(idx, ak)
        {
            anchor_row = Some(row_idx);
        }
    }
    let select_all = maybe_all && selected_count == total;
    if maybe_all && !select_all {
        selected_rows.reserve(selected_count);
        for (row_idx, &entry_idx) in view.ordered_indices.iter().enumerate() {
            if view
                .snapshot
                .is_idx_in_key_set(entry_idx as usize, &view.selected_keys)
            {
                selected_rows.push(row_idx);
            }
        }
    }
    SelectionSyncPlan {
        select_all,
        selected_rows,
        focused_row,
        top_anchor_row: anchor_row,
        ensure_visible_row: if anchor_row.is_none() || view.keep_focused_visible {
            focused_row
        } else {
            None
        },
    }
}

pub fn build_selection_only_plan(view: &CommittedView) -> SelectionSyncPlan {
    let total = view.ordered_indices.len();
    let mut selected_rows = Vec::new();
    let mut selected_count = 0usize;
    let mut focused_row: Option<usize> = None;
    let maybe_all = total > 0 && view.selected_keys.len() >= total;
    for (row_idx, &entry_idx) in view.ordered_indices.iter().enumerate() {
        let idx = entry_idx as usize;
        if view.snapshot.is_idx_in_key_set(idx, &view.selected_keys) {
            selected_count += 1;
            if !maybe_all {
                selected_rows.push(row_idx);
            }
        }
        if focused_row.is_none()
            && let Some(ref fk) = view.focused_key
            && view.snapshot.entry_key_matches(idx, fk)
        {
            focused_row = Some(row_idx);
        }
    }
    let select_all = maybe_all && selected_count == total;
    if maybe_all && !select_all {
        selected_rows.reserve(selected_count);
        for (row_idx, &entry_idx) in view.ordered_indices.iter().enumerate() {
            if view
                .snapshot
                .is_idx_in_key_set(entry_idx as usize, &view.selected_keys)
            {
                selected_rows.push(row_idx);
            }
        }
    }
    SelectionSyncPlan {
        select_all,
        selected_rows,
        focused_row,
        top_anchor_row: None,
        ensure_visible_row: None,
    }
}

pub fn apply_sort_header(hwnd: HWND, sort: SortSpec, active_cols: &[ActiveColumn]) {
    let hdr_raw = unsafe { SendMessageW(hwnd, LVM_GETHEADER, None, None).0 };
    if hdr_raw == 0 {
        return;
    }
    let hdr = HWND(hdr_raw as *mut _);
    let active_col = active_cols.iter().position(|col| match col.kind {
        ActiveColumnKind::Builtin(b) => builtin_sort_column(b) == sort.column,
        ActiveColumnKind::Folder => sort.column == SortColumn::Folder,
        ActiveColumnKind::ShellProp(_) => false,
    });
    let arrow = match sort.direction {
        SortDirection::Ascending => HDF_SORTUP,
        SortDirection::Descending => HDF_SORTDOWN,
    };
    let count = unsafe { SendMessageW(hdr, HDM_GETITEMCOUNT, None, None).0.max(0) as usize }
        .max(active_cols.len());
    for col in 0..count {
        let mut item = HDITEMW {
            mask: HDI_FORMAT,
            ..Default::default()
        };
        unsafe {
            let got = SendMessageW(
                hdr,
                0x120B,
                Some(WPARAM(col)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
            if got.0 != 0 {
                item.fmt.0 &= !(HDF_SORTUP.0 | HDF_SORTDOWN.0);
                if active_col == Some(col) {
                    item.fmt.0 |= arrow.0;
                }
                SendMessageW(
                    hdr,
                    0x120C,
                    Some(WPARAM(col)),
                    Some(LPARAM(&item as *const _ as isize)),
                );
            }
        }
    }
}

pub fn compute_list_column_width(total_width_px: i32, dpi: u32) -> i32 {
    let scale = |dip: i32| -> i32 { (dip * dpi as i32) / 96 };
    let min_w = scale(180);
    let target_w = scale(260);
    let max_w = (total_width_px - scale(24)).max(min_w);
    target_w.clamp(min_w, max_w)
}

pub fn apply_column_widths(hwnd: HWND, widths: &[i32]) {
    if widths.is_empty() {
        return;
    }
    if widths.len() > 1 && widths[1..].iter().all(|&w| w == 0) {
        unsafe {
            SendMessageW(
                hwnd,
                LVM_SETCOLUMNWIDTH,
                Some(WPARAM(0)),
                Some(LPARAM(widths[0] as isize)),
            );
        }
        return;
    }
    for (idx, w) in widths.iter().enumerate() {
        unsafe {
            SendMessageW(
                hwnd,
                LVM_SETCOLUMNWIDTH,
                Some(WPARAM(idx)),
                Some(LPARAM(*w as isize)),
            );
        }
    }
}

fn item_bounds_rect(hwnd: HWND, row: usize) -> Option<RECT> {
    let mut rc = RECT {
        left: LVIR_BOUNDS as i32,
        ..Default::default()
    };
    let ok = unsafe {
        SendMessageW(
            hwnd,
            LVM_GETITEMRECT,
            Some(WPARAM(row)),
            Some(LPARAM(&mut rc as *mut _ as isize)),
        )
        .0
    };
    if ok == 0 { None } else { Some(rc) }
}

fn scroll_row_to_top(hwnd: HWND, row: usize) {
    let count = unsafe { SendMessageW(hwnd, LVM_GETITEMCOUNT, None, None).0.max(0) as usize };
    if count == 0 || row >= count {
        return;
    }
    if row == 0 {
        reset_listview_scroll_origin(hwnd);
        return;
    }
    let view = unsafe { SendMessageW(hwnd, LVM_GETVIEW, None, None).0 as usize };
    match view {
        LV_VIEW_DETAILS => {
            let cur_top =
                unsafe { SendMessageW(hwnd, LVM_GETTOPINDEX, None, None).0.max(0) as usize };
            if cur_top == row {
                return;
            }
            let row_h = item_bounds_rect(hwnd, cur_top)
                .or_else(|| item_bounds_rect(hwnd, 0))
                .map(|r| r.bottom - r.top)
                .unwrap_or(0);
            if row_h > 0 {
                let dy = ((row as i64 - cur_top as i64) * row_h as i64)
                    .clamp(i32::MIN as i64, i32::MAX as i64) as i32;
                unsafe {
                    SendMessageW(hwnd, LVM_SCROLL, Some(WPARAM(0)), Some(LPARAM(dy as isize)));
                }
                let after_top =
                    unsafe { SendMessageW(hwnd, LVM_GETTOPINDEX, None, None).0.max(0) as usize };
                if after_top != row && after_top != cur_top {
                    let residual_dy = ((row as i64 - after_top as i64) * row_h as i64)
                        .clamp(i32::MIN as i64, i32::MAX as i64)
                        as i32;
                    if residual_dy != 0 {
                        unsafe {
                            SendMessageW(
                                hwnd,
                                LVM_SCROLL,
                                Some(WPARAM(0)),
                                Some(LPARAM(residual_dy as isize)),
                            );
                        }
                    }
                }
            } else {
                unsafe {
                    SendMessageW(hwnd, LVM_ENSUREVISIBLE, Some(WPARAM(row)), Some(LPARAM(0)));
                }
            }
        }
        LV_VIEW_LIST => {
            let cur_top =
                unsafe { SendMessageW(hwnd, LVM_GETTOPINDEX, None, None).0.max(0) as usize };
            if cur_top == row {
                return;
            }
            if let (Some(cur_rc), Some(target_rc)) =
                (item_bounds_rect(hwnd, cur_top), item_bounds_rect(hwnd, row))
            {
                let dx_px = target_rc.left - cur_rc.left;
                if dx_px != 0 {
                    unsafe {
                        SendMessageW(
                            hwnd,
                            LVM_SCROLL,
                            Some(WPARAM(dx_px as usize)),
                            Some(LPARAM(0)),
                        );
                    }
                }
            } else {
                unsafe {
                    SendMessageW(hwnd, LVM_ENSUREVISIBLE, Some(WPARAM(row)), Some(LPARAM(0)));
                }
            }
        }
        LV_VIEW_ICON | LV_VIEW_SMALLICON => {
            let mut si = SCROLLINFO {
                cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
                fMask: SIF_POS,
                ..Default::default()
            };
            let vpos = if unsafe { GetScrollInfo(hwnd, SB_VERT, &mut si) }.is_ok() {
                si.nPos
            } else {
                0
            };
            if let (Some(first_rc), Some(target_rc)) =
                (item_bounds_rect(hwnd, 0), item_bounds_rect(hwnd, row))
            {
                let top_origin = first_rc.top + vpos;
                let dy = target_rc.top - top_origin;
                if dy != 0 {
                    unsafe {
                        SendMessageW(hwnd, LVM_SCROLL, Some(WPARAM(0)), Some(LPARAM(dy as isize)));
                    }
                }
            } else {
                unsafe {
                    SendMessageW(hwnd, LVM_ENSUREVISIBLE, Some(WPARAM(row)), Some(LPARAM(0)));
                }
            }
        }
        _ => unsafe {
            SendMessageW(hwnd, LVM_ENSUREVISIBLE, Some(WPARAM(row)), Some(LPARAM(0)));
        },
    }
}

fn reset_listview_scroll_origin(hwnd: HWND) {
    unsafe {
        SendMessageW(hwnd, WM_HSCROLL, Some(WPARAM(SB_LEFT.0 as usize)), None);
        SendMessageW(hwnd, WM_VSCROLL, Some(WPARAM(SB_TOP.0 as usize)), None);
        SendMessageW(hwnd, LVM_ENSUREVISIBLE, Some(WPARAM(0)), Some(LPARAM(0)));

        let mut hsi = SCROLLINFO {
            cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
            fMask: SIF_POS,
            ..Default::default()
        };
        let dx = if GetScrollInfo(hwnd, SB_HORZ, &mut hsi).is_ok() && hsi.nPos > 0 {
            -hsi.nPos
        } else {
            0
        };
        let mut vsi = SCROLLINFO {
            cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
            fMask: SIF_POS,
            ..Default::default()
        };
        let dy = if GetScrollInfo(hwnd, SB_VERT, &mut vsi).is_ok() && vsi.nPos > 0 {
            -vsi.nPos
        } else {
            0
        };
        if dx != 0 || dy != 0 {
            SendMessageW(
                hwnd,
                LVM_SCROLL,
                Some(WPARAM(dx as usize)),
                Some(LPARAM(dy as isize)),
            );
        }
    }
}

/// How to select `rows` (in order) of a list without a selection: whether to select all rows at
/// once first, and then the rows to change one by one. The control needs a message for each single
/// row, but only one for all rows.
fn selection_steps(rows: &[usize], total: usize) -> (bool, Cow<'_, [usize]>) {
    let in_order = rows.is_sorted_by(|a, b| a < b) && rows.last().is_none_or(|&r| r < total);
    if !in_order || rows.len() * 2 <= total {
        return (false, Cow::Borrowed(rows));
    }
    let mut selected = rows.iter().peekable();
    let others = (0..total).filter(|row| selected.next_if_eq(&row).is_none());
    (true, Cow::Owned(others.collect()))
}

pub fn apply_selection_sync_plan(hwnd: HWND, plan: &SelectionSyncPlan) {
    unsafe {
        let clear_item = LVITEMW {
            stateMask: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
            state: LIST_VIEW_ITEM_STATE_FLAGS(0),
            ..Default::default()
        };
        SendMessageW(
            hwnd,
            LVM_SETITEMSTATE,
            Some(WPARAM(usize::MAX)),
            Some(LPARAM(&clear_item as *const _ as isize)),
        );

        let sel_item = LVITEMW {
            stateMask: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0),
            state: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0),
            ..Default::default()
        };
        let total = SendMessageW(hwnd, LVM_GETITEMCOUNT, None, None).0.max(0) as usize;
        let (all_first, rows) = if plan.select_all {
            (true, Cow::default())
        } else {
            selection_steps(&plan.selected_rows, total)
        };
        if all_first {
            SendMessageW(
                hwnd,
                LVM_SETITEMSTATE,
                Some(WPARAM(usize::MAX)),
                Some(LPARAM(&sel_item as *const _ as isize)),
            );
        }
        let row_item = if all_first { &clear_item } else { &sel_item };
        for &row_idx in rows.iter() {
            SendMessageW(
                hwnd,
                LVM_SETITEMSTATE,
                Some(WPARAM(row_idx)),
                Some(LPARAM(row_item as *const _ as isize)),
            );
        }

        if let Some(foc_row) = plan.focused_row {
            let foc_item = LVITEMW {
                stateMask: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_FOCUSED.0),
                state: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_FOCUSED.0),
                ..Default::default()
            };
            SendMessageW(
                hwnd,
                LVM_SETITEMSTATE,
                Some(WPARAM(foc_row)),
                Some(LPARAM(&foc_item as *const _ as isize)),
            );
        }

        if let Some(top_row) = plan.top_anchor_row {
            scroll_row_to_top(hwnd, top_row);
        }

        if let Some(row) = plan.ensure_visible_row {
            SendMessageW(hwnd, LVM_ENSUREVISIBLE, Some(WPARAM(row)), Some(LPARAM(0)));
        }
    }
}

pub fn apply_virtual_count_and_selection(
    hwnd: HWND,
    count: usize,
    invalidate: bool,
    reset_scroll: bool,
    plan: Option<&SelectionSyncPlan>,
) {
    let prev_top = unsafe { SendMessageW(hwnd, LVM_GETTOPINDEX, None, None).0.max(0) as usize };
    if reset_scroll || count == 0 || (count > 0 && prev_top >= count) {
        reset_listview_scroll_origin(hwnd);
    }
    let mut flags = 0usize;
    if !invalidate {
        flags |= LVSICF_NOINVALIDATEALL as usize;
    }
    if !reset_scroll {
        flags |= LVSICF_NOSCROLL as usize;
    }
    unsafe {
        SendMessageW(
            hwnd,
            LVM_SETITEMCOUNT,
            Some(WPARAM(count)),
            Some(LPARAM(flags as isize)),
        );
    }
    if let Some(p) = plan {
        apply_selection_sync_plan(hwnd, p);
    }
    if count > 0
        && plan.is_none_or(|p| p.top_anchor_row.is_none() && p.ensure_visible_row.is_none())
        && (reset_scroll
            || unsafe { SendMessageW(hwnd, LVM_GETTOPINDEX, None, None).0.max(0) as usize }
                >= count)
    {
        unsafe {
            SendMessageW(hwnd, LVM_ENSUREVISIBLE, Some(WPARAM(0)), Some(LPARAM(0)));
            let mut hsi = SCROLLINFO {
                cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
                fMask: SIF_POS,
                ..Default::default()
            };
            if GetScrollInfo(hwnd, SB_HORZ, &mut hsi).is_ok() && hsi.nPos > 0 {
                SendMessageW(hwnd, WM_HSCROLL, Some(WPARAM(SB_LEFT.0 as usize)), None);
            }
        }
    }
    if invalidate {
        unsafe {
            if count > 0 {
                SendMessageW(
                    hwnd,
                    LVM_REDRAWITEMS,
                    Some(WPARAM(0)),
                    Some(LPARAM((count - 1) as isize)),
                );
            }
            let _ = InvalidateRect(Some(hwnd), None, true);
        }
    }
}

pub fn scroll_top_threshold(page: usize) -> usize {
    (page / 2).clamp(5, 15)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::entry::{DirSnapshot, EntryKey, EntryRecord};
    use crate::model::filter::build_projection;
    use crate::model::location::WidePath;
    use std::sync::Arc;

    #[test]
    fn selection_sync_plan_maps_keys_to_rows() {
        let wp = Arc::new(WidePath::from_str_lossless(r"C:\Temp"));
        let mut snap = DirSnapshot::new(wp);
        for name in ["alpha.txt", "beta.txt", "gamma.txt"] {
            let off = snap.name_arena.len() as u32;
            snap.name_arena.extend(name.encode_utf16());
            snap.entries.push(EntryRecord {
                name_offset: off,
                name_len: name.encode_utf16().count() as u16,
                ext_offset: 0,
                attrs: 0x20,
                reparse_tag: 0,
                size: 10,
                modified_ft: 0,
            });
        }
        snap.is_complete = true;
        let snap = Arc::new(snap);
        let (ordered_indices, stats) = build_projection(&snap, "", true, SortSpec::default());
        let beta = EntryKey::from_slice(&"beta.txt".encode_utf16().collect::<Vec<u16>>());
        let gamma = EntryKey::from_slice(&"gamma.txt".encode_utf16().collect::<Vec<u16>>());
        let mut sel = HashSet::new();
        sel.insert(beta.clone());
        sel.insert(gamma);
        let view = CommittedView {
            location: Location::ThisPc,
            snapshot: snap,
            ordered_indices,
            base_sorted: None,
            stats,
            sort: SortSpec::default(),
            filter_text: String::new(),
            show_hidden: true,
            selected_keys: sel,
            focused_key: Some(beta),
            top_anchor_key: None,
            keep_focused_visible: true,
            is_streaming: false,
            is_dirty: false,
        };

        let plan = build_selection_sync_plan(&view);
        assert_eq!(plan.selected_rows, vec![1, 2]);
        assert_eq!(plan.focused_row, Some(1));
        assert_eq!(plan.top_anchor_row, None);
        assert_eq!(plan.ensure_visible_row, Some(1));
    }

    #[test]
    fn image_list_geometry_keeps_square_icons_and_per_file_extensions() {
        for (row_h, dpi, expected_icon) in [(30, 96, 16), (45, 144, 24), (60, 192, 32)] {
            let (slot_w, slot_h, icon_sz) = compute_image_list_geometry(row_h, dpi);
            assert_eq!(icon_sz, expected_icon);
            assert!(slot_w >= icon_sz);
            assert!(slot_h >= icon_sz);
        }
        assert!(is_per_file_icon_ext(".exe"));
        assert!(is_per_file_icon_ext(".lnk"));
        assert!(is_per_file_icon_ext(".ico"));
        assert!(!is_per_file_icon_ext(".png"));
        assert!(!is_per_file_icon_ext(".md"));
    }

    #[test]
    fn eject_button_rect_tracks_horizontal_scroll_and_vertical_center() {
        let scrolled = RECT {
            left: -40,
            top: 100,
            right: 500,
            bottom: 130,
        };
        let btn = eject_button_rect(&scrolled, 220, FolderViewMode::Detailed);
        assert_eq!(btn.right, 176);
        assert_eq!(btn.left, 158);
        assert_eq!(btn.top, 106);
        assert_eq!(btn.bottom, 124);

        let thumb = RECT {
            left: 10,
            top: 20,
            right: 130,
            bottom: 160,
        };
        let thumb_btn = eject_button_rect(&thumb, 220, FolderViewMode::Thumbnails);
        assert_eq!(thumb_btn.right, 128);
        assert_eq!(thumb_btn.top, 22);
    }

    #[test]
    fn scroll_top_threshold_scales_and_clamps() {
        assert_eq!(scroll_top_threshold(0), 5);
        assert_eq!(scroll_top_threshold(8), 5);
        assert_eq!(scroll_top_threshold(10), 5);
        assert_eq!(scroll_top_threshold(20), 10);
        assert_eq!(scroll_top_threshold(30), 15);
        assert_eq!(scroll_top_threshold(80), 15);
    }

    #[test]
    fn thumbnail_frame_bottom_aligns_and_centers_horizontally() {
        assert_eq!(compute_thumbnail_frame(128, 128, 72), (0, 54));
        assert_eq!(compute_thumbnail_frame(128, 72, 128), (28, 0));
        assert_eq!(compute_thumbnail_frame(128, 64, 64), (32, 62));
    }

    #[test]
    fn selection_sync_plan_separates_top_anchor_and_keep_focused_visible() {
        let wp = Arc::new(WidePath::from_str_lossless(r"C:\Temp"));
        let mut snap = DirSnapshot::new(wp);
        for name in ["alpha.txt", "beta.txt", "gamma.txt", "delta.txt"] {
            let off = snap.name_arena.len() as u32;
            snap.name_arena.extend(name.encode_utf16());
            snap.entries.push(EntryRecord {
                name_offset: off,
                name_len: name.encode_utf16().count() as u16,
                ext_offset: 0,
                attrs: 0x20,
                reparse_tag: 0,
                size: 10,
                modified_ft: 0,
            });
        }
        snap.is_complete = true;
        let snap = Arc::new(snap);
        let (ordered_indices, stats) = build_projection(&snap, "", true, SortSpec::default());
        let alpha = EntryKey::from_slice(&"alpha.txt".encode_utf16().collect::<Vec<u16>>());
        let beta = EntryKey::from_slice(&"beta.txt".encode_utf16().collect::<Vec<u16>>());
        let delta = EntryKey::from_slice(&"delta.txt".encode_utf16().collect::<Vec<u16>>());
        let mut view = CommittedView {
            location: Location::ThisPc,
            snapshot: snap,
            ordered_indices,
            base_sorted: None,
            stats,
            sort: SortSpec::default(),
            filter_text: String::new(),
            show_hidden: true,
            selected_keys: HashSet::from([delta.clone()]),
            focused_key: Some(delta),
            top_anchor_key: Some(beta),
            keep_focused_visible: true,
            is_streaming: false,
            is_dirty: false,
        };

        let plan_keep = build_selection_sync_plan(&view);
        assert_eq!(plan_keep.selected_rows, vec![2]);
        assert_eq!(plan_keep.focused_row, Some(2));
        assert_eq!(plan_keep.top_anchor_row, Some(1));
        assert_eq!(plan_keep.ensure_visible_row, Some(2));

        view.keep_focused_visible = false;
        let plan_nokeep = build_selection_sync_plan(&view);
        assert_eq!(plan_nokeep.top_anchor_row, Some(1));
        assert_eq!(plan_nokeep.ensure_visible_row, None);

        // Missing top_anchor_key falls back to ensure_visible_row = focused_row even when keep_focused_visible == false
        view.top_anchor_key = Some(EntryKey::from_slice(
            &"missing.txt".encode_utf16().collect::<Vec<u16>>(),
        ));
        let plan_missing_anchor = build_selection_sync_plan(&view);
        assert_eq!(plan_missing_anchor.top_anchor_row, None);
        assert_eq!(plan_missing_anchor.ensure_visible_row, Some(2));

        view.top_anchor_key = Some(alpha);
        let plan_sel_only = build_selection_only_plan(&view);
        assert_eq!(plan_sel_only.selected_rows, vec![2]);
        assert_eq!(plan_sel_only.focused_row, Some(2));
        assert_eq!(plan_sel_only.top_anchor_row, None);
        assert_eq!(plan_sel_only.ensure_visible_row, None);
    }

    struct LiveListViewHarness {
        parent: HWND,
        ctrl: ListViewController,
    }

    impl LiveListViewHarness {
        fn new(width: i32, height: i32) -> Self {
            use std::sync::Once;
            use windows::Win32::Foundation::LRESULT;
            use windows::Win32::System::LibraryLoader::GetModuleHandleW;
            use windows::Win32::UI::Controls::{
                ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx,
            };
            use windows::Win32::UI::WindowsAndMessaging::{
                DefWindowProcW, MoveWindow, RegisterClassExW, WNDCLASSEXW, WS_POPUP,
            };

            unsafe extern "system" fn test_wndproc(
                hwnd: HWND,
                msg: u32,
                wparam: WPARAM,
                lparam: LPARAM,
            ) -> LRESULT {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }

            static INIT: Once = Once::new();
            let class_name: Vec<u16> = "LcListViewTestHost\0".encode_utf16().collect();
            let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).unwrap().into() };
            INIT.call_once(|| {
                let icc = INITCOMMONCONTROLSEX {
                    dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                    dwICC: ICC_LISTVIEW_CLASSES,
                };
                unsafe {
                    let _ = InitCommonControlsEx(&icc);
                    let wc = WNDCLASSEXW {
                        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                        lpfnWndProc: Some(test_wndproc),
                        hInstance: hinst,
                        lpszClassName: PCWSTR(class_name.as_ptr()),
                        ..Default::default()
                    };
                    RegisterClassExW(&wc);
                }
            });

            let parent = unsafe {
                CreateWindowExW(
                    Default::default(),
                    PCWSTR(class_name.as_ptr()),
                    PCWSTR::null(),
                    WS_POPUP,
                    0,
                    0,
                    width,
                    height,
                    None,
                    None,
                    Some(hinst),
                    None,
                )
                .expect("CreateWindowExW test host")
            };
            let ctrl = ListViewController::create(parent, hinst, 30, 96);
            unsafe {
                let _ = MoveWindow(ctrl.hwnd, 0, 0, width, height, false);
            }
            Self { parent, ctrl }
        }
    }

    impl Drop for LiveListViewHarness {
        fn drop(&mut self) {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.parent);
            }
        }
    }

    fn make_numbered_view(count: usize) -> CommittedView {
        let wp = Arc::new(WidePath::from_str_lossless(r"I:\Music"));
        let mut snap = DirSnapshot::new(wp);
        for i in 0..count {
            let name = format!("Artist_{i:04}");
            let off = snap.name_arena.len() as u32;
            snap.name_arena.extend(name.encode_utf16());
            snap.entries.push(EntryRecord {
                name_offset: off,
                name_len: name.encode_utf16().count() as u16,
                ext_offset: 0,
                attrs: FILE_ATTRIBUTE_DIRECTORY.0,
                reparse_tag: 0,
                size: 0,
                modified_ft: 0,
            });
        }
        snap.is_complete = true;
        let snap = Arc::new(snap);
        let (ordered_indices, stats) = build_projection(&snap, "", true, SortSpec::default());
        CommittedView {
            location: Location::FsPath(WidePath::from_str_lossless(r"I:\Music")),
            snapshot: snap,
            ordered_indices,
            base_sorted: None,
            stats,
            sort: SortSpec::default(),
            filter_text: String::new(),
            show_hidden: true,
            selected_keys: HashSet::new(),
            focused_key: None,
            top_anchor_key: None,
            keep_focused_visible: true,
            is_streaming: false,
            is_dirty: false,
        }
    }

    #[test]
    fn live_listview_back_navigation_restores_exact_viewport_and_selection_in_details() {
        let host = LiveListViewHarness::new(640, 360);
        let mut view = make_numbered_view(190);
        apply_virtual_count_and_selection(host.ctrl.hwnd, 190, true, true, None);

        // Scroll row 75 to top and select/focus row 80 (inside ~10-row viewport)
        let k80 = view.snapshot.entry_key(80);
        let initial_plan = SelectionSyncPlan {
            select_all: false,
            selected_rows: vec![80],
            focused_row: Some(80),
            top_anchor_row: Some(75),
            ensure_visible_row: Some(80),
        };
        apply_selection_sync_plan(host.ctrl.hwnd, &initial_plan);
        assert_eq!(host.ctrl.top_visible_row(), 75);
        assert!(host.ctrl.is_row_visible(80));

        host.ctrl.read_selected_rows_into_model(&mut view);
        assert_eq!(
            view.top_anchor_key,
            Some(view.snapshot.entry_key(75)),
            "top_anchor_key should capture row 75"
        );
        assert_eq!(view.focused_key, Some(k80.clone()));
        assert!(view.selected_keys.contains(&k80));
        assert!(view.keep_focused_visible);

        // Simulate double-clicking into child folder with 1 item
        apply_virtual_count_and_selection(host.ctrl.hwnd, 1, true, true, None);
        assert_eq!(host.ctrl.top_visible_row(), 0);

        // Simulate navigating Back: first streaming batch (64 items, rows 75/80 not present yet)
        let first_batch_plan = SelectionSyncPlan {
            select_all: false,
            selected_rows: Vec::new(),
            focused_row: None,
            top_anchor_row: None,
            ensure_visible_row: None,
        };
        apply_virtual_count_and_selection(host.ctrl.hwnd, 64, true, true, Some(&first_batch_plan));

        // Final projection arrives with all 190 items (reset_scroll = false)
        let restore_plan = build_selection_sync_plan(&view);
        apply_virtual_count_and_selection(host.ctrl.hwnd, 190, true, false, Some(&restore_plan));

        assert_eq!(host.ctrl.top_visible_row(), 75);
        assert!(host.ctrl.is_row_visible(80));
        assert_eq!(host.ctrl.focused_row(), Some(80));
    }

    #[test]
    fn a_large_selection_is_set_by_changing_only_the_other_rows() {
        let host = LiveListViewHarness::new(640, 360);
        let hwnd = host.ctrl.hwnd;
        let total = 500usize;
        let mut view = make_numbered_view(total);
        apply_virtual_count_and_selection(hwnd, total, true, true, None);
        let all_but = |out: &[usize]| (0..total).filter(|r| !out.contains(r)).collect::<Vec<_>>();
        for (rows, steps) in [
            (all_but(&[499]), 1),
            (all_but(&[0, 7, 8, 250]), 4),
            (all_but(&[]), 0),
            ((0..251).collect(), 249),
            ((0..250).collect(), 250),
            (vec![3], 1),
            (vec![], 0),
        ] {
            assert_eq!(selection_steps(&rows, total).1.len(), steps);
            view.selected_keys = rows.iter().map(|&r| view.snapshot.entry_key(r)).collect();
            view.focused_key = Some(view.snapshot.entry_key(7));
            let want = view.selected_keys.clone();
            let plan = build_selection_only_plan(&view);
            apply_virtual_count_and_selection(hwnd, total, true, false, Some(&plan));
            host.ctrl.read_selected_rows_into_model(&mut view);
            assert_eq!(view.selected_keys, want);
            assert_eq!(host.ctrl.focused_row(), Some(7));
        }
        // Rows in another order, or beyond the end, are set one by one as they are.
        for rows in [vec![2, 1, 0], vec![0, 1, 1], vec![0, 1, 3]] {
            assert_eq!(selection_steps(&rows, 3), (false, Cow::Borrowed(&rows[..])));
        }
    }

    #[test]
    fn live_listview_shrunk_viewport_keeps_focused_row_visible_and_respects_scrolled_away_focus() {
        use windows::Win32::UI::WindowsAndMessaging::MoveWindow;

        let host = LiveListViewHarness::new(640, 150);
        apply_virtual_count_and_selection(host.ctrl.hwnd, 190, true, true, None);

        // With ~4 rows visible, row 75 at top would put row 85 below the viewport,
        // so keep_focused_visible safety net ensures row 85 is visible.
        let shrunk_plan = SelectionSyncPlan {
            select_all: false,
            selected_rows: vec![85],
            focused_row: Some(85),
            top_anchor_row: Some(75),
            ensure_visible_row: Some(85),
        };
        apply_selection_sync_plan(host.ctrl.hwnd, &shrunk_plan);
        assert!(host.ctrl.is_row_visible(85));

        // Now resize back to 360px and restore a scrolled-away focus (keep_focused_visible = false -> ensure_visible_row = None)
        unsafe {
            let _ = MoveWindow(host.ctrl.hwnd, 0, 0, 640, 360, false);
        }
        apply_virtual_count_and_selection(host.ctrl.hwnd, 1, true, true, None);
        let away_plan = SelectionSyncPlan {
            select_all: false,
            selected_rows: vec![1],
            focused_row: Some(1),
            top_anchor_row: Some(75),
            ensure_visible_row: None,
        };
        apply_virtual_count_and_selection(host.ctrl.hwnd, 190, true, false, Some(&away_plan));
        assert_eq!(host.ctrl.top_visible_row(), 75);
        assert!(!host.ctrl.is_row_visible(1));
    }

    #[test]
    fn live_listview_restores_viewport_across_list_small_icons_and_thumbnails() {
        let mut host = LiveListViewHarness::new(640, 360);
        for mode in [
            FolderViewMode::List,
            FolderViewMode::SmallIcons,
            FolderViewMode::Thumbnails,
        ] {
            host.ctrl.set_view_mode(mode, 96);
            let mut view = make_numbered_view(190);
            apply_virtual_count_and_selection(host.ctrl.hwnd, 190, true, true, None);

            // Scroll to reveal row 85 and focus/select it
            let seed_plan = SelectionSyncPlan {
                select_all: false,
                selected_rows: vec![85],
                focused_row: Some(85),
                top_anchor_row: None,
                ensure_visible_row: Some(85),
            };
            apply_selection_sync_plan(host.ctrl.hwnd, &seed_plan);
            assert!(
                host.ctrl.is_row_visible(85),
                "row 85 should be visible after seed in {mode:?}"
            );

            host.ctrl.read_selected_rows_into_model(&mut view);
            assert!(
                view.top_anchor_key.is_some(),
                "top_anchor_key should be captured in {mode:?}"
            );
            let captured_top = host.ctrl.top_visible_row_for_count(190);
            assert!(
                captured_top > 0,
                "captured top row ({captured_top}) should be > 0 in {mode:?}"
            );

            // Navigate to 1-item folder, then restore 190 items using ONLY top_anchor_row
            // (ensure_visible_row = None) to prove scroll_row_to_top works without ensure_visible fallback.
            apply_virtual_count_and_selection(host.ctrl.hwnd, 1, true, true, None);
            let mut anchor_only_view = view.clone();
            anchor_only_view.keep_focused_visible = false;
            let anchor_only_plan = build_selection_sync_plan(&anchor_only_view);
            assert_eq!(anchor_only_plan.ensure_visible_row, None);
            apply_virtual_count_and_selection(
                host.ctrl.hwnd,
                190,
                true,
                false,
                Some(&anchor_only_plan),
            );
            let restored_top = host.ctrl.top_visible_row_for_count(190);
            assert!(
                restored_top > 0 && restored_top.abs_diff(captured_top) <= 1,
                "top_anchor_row restore drifted in {mode:?}: captured={captured_top}, restored={restored_top}"
            );
            assert!(
                host.ctrl.is_row_visible(85),
                "row 85 should remain visible after Back restore in {mode:?}"
            );
        }
    }

    #[test]
    fn list_column_width_scales_with_dpi_and_clamps_narrow_panes() {
        assert_eq!(compute_list_column_width(1000, 96), 260);
        assert_eq!(compute_list_column_width(1000, 144), 390);
        assert_eq!(compute_list_column_width(1500, 192), 520);
        assert_eq!(compute_list_column_width(220, 96), 196);
        assert_eq!(compute_list_column_width(120, 96), 180);
    }

    #[test]
    fn live_listview_rebuild_columns_updates_headers_and_sort_mapping() {
        use crate::shell::columns::{
            COL_ATTRIBUTES, COL_DATE_CREATED, resolve_descriptor_by_canonical,
        };
        let mut host = LiveListViewHarness::new(800, 320);
        let cols = vec![
            ActiveColumn::from_descriptor(&resolve_descriptor_by_canonical(COL_NAME, &[])),
            ActiveColumn::from_descriptor(&resolve_descriptor_by_canonical(COL_DATE_CREATED, &[])),
            ActiveColumn::from_descriptor(&resolve_descriptor_by_canonical(COL_ATTRIBUTES, &[])),
        ];
        host.ctrl.rebuild_columns(cols, 96, false);
        let hdr = host.ctrl.header_hwnd().expect("header hwnd");
        let cnt = unsafe { SendMessageW(hdr, HDM_GETITEMCOUNT, None, None).0 };
        assert_eq!(cnt, 3);
        assert_eq!(host.ctrl.column_sort_at(0), Some(SortColumn::Name));
        assert_eq!(host.ctrl.column_sort_at(1), Some(SortColumn::DateCreated));
        assert_eq!(host.ctrl.column_sort_at(2), Some(SortColumn::Attributes));
    }

    #[test]
    fn first_shell_property_values_refresh_cached_rows() {
        let mut host = LiveListViewHarness::new(800, 320);
        let blank_row = || CachedRowDisplay {
            cells: vec![vec![0]],
            icon_idx: 0,
        };
        let vals = |v: &str| vec![("System.Author".to_string(), v.to_string())];

        host.ctrl.cell_cache.insert(0, blank_row());
        assert!(host.ctrl.install_shell_props("k1", vals("Ann")));
        assert!(host.ctrl.cell_cache.is_empty());

        // Values that leave the cells as they are drawn do not cost a repaint.
        host.ctrl.cell_cache.insert(0, blank_row());
        assert!(!host.ctrl.install_shell_props("k1", vals("Ann")));
        assert!(!host.ctrl.install_shell_props("k2", vals("")));
        assert_eq!(host.ctrl.cell_cache.len(), 1);
    }

    #[test]
    fn shell_prop_batch_is_replaced_once_its_rows_leave_the_view() {
        let set = |keys: &[&str]| keys.iter().map(|k| k.to_string()).collect::<HashSet<_>>();
        // Nothing running: rows left over from a cancelled batch must be asked for again.
        assert!(!shell_prop_batch_is_current(&set(&[]), &set(&["a"])));
        assert!(shell_prop_batch_is_current(
            &set(&["a", "b"]),
            &set(&["a", "b", "c"])
        ));
        assert!(!shell_prop_batch_is_current(
            &set(&["a", "b"]),
            &set(&["b", "c"])
        ));
    }

    #[test]
    fn rebuilt_image_list_keeps_resolved_icons() {
        use windows::Win32::UI::WindowsAndMessaging::{CopyIcon, IDI_APPLICATION, LoadIconW};
        let mut host = LiveListViewHarness::new(800, 320);
        let jobs = JobRuntime::start(HWND::default(), None);
        let view = make_numbered_view(2);
        let icon = unsafe { CopyIcon(LoadIconW(None, IDI_APPLICATION).unwrap()).unwrap() };
        let mut icons = IconCache::new();
        host.ctrl.register_resolved_icon("<DIR>", icon);
        icons.insert("<DIR>".to_string(), 96, "File folder".to_string(), icon);
        host.ctrl.ensure_row_cached(0, &view, &icons, &jobs, 96);
        assert_ne!(host.ctrl.cell_cache[&0].icon_idx, host.ctrl.folder_icon_idx);

        host.ctrl.rebuild_image_list(24, 96);
        host.ctrl.ensure_row_cached(0, &view, &icons, &jobs, 96);
        host.ctrl.ensure_row_cached(1, &view, &icons, &jobs, 96);
        let idx = host.ctrl.cell_cache[&0].icon_idx;
        assert_ne!(idx, host.ctrl.folder_icon_idx);
        assert_eq!(host.ctrl.cell_cache[&1].icon_idx, idx);
        assert_eq!(host.ctrl.icon_indices.len(), 1);
    }
}
