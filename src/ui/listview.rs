use crate::jobs::{IconCache, JobRuntime};
use crate::model::location::Location;
use crate::model::sort::{SortColumn, SortDirection, SortSpec, natural_cmp_u16};
use crate::model::tab::CommittedView;
use crate::ui::theme::ThemeResources;
use std::collections::{HashMap, HashSet};
use windows::Win32::Foundation::{FILETIME, HINSTANCE, HWND, LPARAM, SYSTEMTIME, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, FrameRect, GetDC, InvalidateRect, PatBlt, ReleaseDC,
    SelectObject, WHITENESS,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_SYSTEM, FileTimeToLocalFileTime,
};
use windows::Win32::System::Time::FileTimeToSystemTime;
use windows::Win32::UI::Controls::{
    CDDS_ITEMPOSTPAINT, CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDRF_DODEFAULT, CDRF_NEWFONT,
    CDRF_NOTIFYITEMDRAW, CDRF_NOTIFYPOSTPAINT, HDF_SORTDOWN, HDF_SORTUP, HDI_FORMAT, HDITEMW,
    HIMAGELIST, ILC_COLOR32, ILC_MASK, ImageList_Add, ImageList_Create, ImageList_Destroy,
    LIST_VIEW_ITEM_STATE_FLAGS, LVCF_FMT, LVCF_SUBITEM, LVCF_TEXT, LVCF_WIDTH, LVCFMT_LEFT,
    LVCFMT_RIGHT, LVCOLUMNW, LVIF_IMAGE, LVIF_TEXT, LVIS_FOCUSED, LVIS_SELECTED, LVITEMW,
    LVM_ENSUREVISIBLE, LVM_GETHEADER, LVM_GETITEMSTATE, LVM_GETNEXTITEM, LVM_GETTOPINDEX,
    LVM_INSERTCOLUMNW, LVM_REDRAWITEMS, LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE,
    LVM_SETIMAGELIST, LVM_SETITEMCOUNT, LVM_SETITEMSTATE, LVNI_FOCUSED, LVNI_SELECTED,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_OWNERDATA, LVS_REPORT, LVS_SHAREIMAGELISTS,
    LVS_SHOWSELALWAYS, LVSICF_NOINVALIDATEALL, LVSICF_NOSCROLL, LVSIL_SMALL, NMLVCACHEHINT,
    NMLVCUSTOMDRAW, NMLVDISPINFOW, NMLVFINDITEMW, NMLVODSTATECHANGE, WC_LISTVIEWW,
};
use windows::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SMALLICON, SHGFI_USEFILEATTRIBUTES,
    SHGetFileInfoW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DI_MASK, DI_NORMAL, DestroyIcon, DrawIconEx, HICON, SendMessageW, WM_SETFONT,
    WS_CHILD, WS_CLIPSIBLINGS, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::PCWSTR;

pub const IDC_LISTVIEW: usize = 1001;

#[derive(Clone)]
struct CachedRowDisplay {
    name_z: Vec<u16>,
    date_z: Vec<u16>,
    type_z: Vec<u16>,
    size_z: Vec<u16>,
    folder_z: Vec<u16>,
    icon_idx: i32,
}

pub struct ListViewController {
    pub hwnd: HWND,
    image_list: HIMAGELIST,
    icon_indices: HashMap<String, i32>,
    folder_icon_idx: i32,
    file_icon_idx: i32,
    cell_cache: HashMap<usize, CachedRowDisplay>,
    cache_rev: u64,
    pub col_widths: [i32; 5],
    pub visible_cols: [bool; 5],
    pub row_height: i32,
    pub slot_w: i32,
    pub icon_size: i32,
    pub suppressing_sel_events: bool,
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
            let ex_style = LVS_EX_DOUBLEBUFFER | LVS_EX_FULLROWSELECT;
            SendMessageW(
                hwnd,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(ex_style as usize)),
                Some(LPARAM(ex_style as isize)),
            );
        }

        let mut ctrl = Self {
            hwnd,
            image_list: HIMAGELIST::default(),
            icon_indices: HashMap::new(),
            folder_icon_idx: 0,
            file_icon_idx: 1,
            cell_cache: HashMap::with_capacity(256),
            cache_rev: 0,
            col_widths: [320, 190, 175, 110, 0],
            visible_cols: [true, true, true, true, false],
            row_height,
            slot_w: 18,
            icon_size: 16,
            suppressing_sel_events: false,
        };

        ctrl.insert_columns(dpi);
        ctrl.rebuild_image_list(row_height, dpi);
        ctrl
    }

    fn insert_columns(&mut self, dpi: u32) {
        let scale = |dip: i32| -> i32 { (dip * dpi as i32) / 96 };
        let specs = [
            ("Name", LVCFMT_LEFT, scale(320)),
            ("Date modified", LVCFMT_LEFT, scale(190)),
            ("Type", LVCFMT_LEFT, scale(175)),
            ("Size", LVCFMT_RIGHT, scale(110)),
            ("Folder", LVCFMT_LEFT, 0),
        ];
        for (idx, (title, fmt, width)) in specs.iter().enumerate() {
            let mut title_w: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
            let col = LVCOLUMNW {
                mask: LVCF_FMT | LVCF_WIDTH | LVCF_TEXT | LVCF_SUBITEM,
                fmt: *fmt,
                cx: *width,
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
        if idx >= 0 {
            self.icon_indices.insert(ext_key.to_string(), idx);
            self.cell_cache.clear();
            Some(idx)
        } else {
            None
        }
    }

    pub fn apply_theme(&self, theme: &ThemeResources) {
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

    pub fn compute_column_layout(
        &mut self,
        total_width_px: i32,
        dip_width: i32,
        dpi: u32,
        show_folder_col: bool,
    ) -> [i32; 5] {
        let scale = |dip: i32| -> i32 { (dip * dpi as i32) / 96 };
        let show_type = dip_width >= if show_folder_col { 820 } else { 680 };
        let show_size = dip_width >= if show_folder_col { 640 } else { 560 };
        let show_date = dip_width >= if show_folder_col { 520 } else { 480 };

        let date_w = if show_date { scale(170) } else { 0 };
        let type_w = if show_type { scale(155) } else { 0 };
        let size_w = if show_size { scale(95) } else { 0 };
        let folder_w = if show_folder_col {
            if dip_width >= 480 {
                scale(200)
            } else {
                scale(120)
            }
        } else {
            0
        };
        let scroll_reserve = scale(22);
        let name_w =
            (total_width_px - date_w - type_w - size_w - folder_w - scroll_reserve).max(scale(160));

        self.visible_cols = [true, show_date, show_type, show_size, show_folder_col];
        self.col_widths = [name_w, date_w, type_w, size_w, folder_w];
        self.col_widths
    }

    pub fn invalidate_cache(&mut self, rev: u64) {
        self.cache_rev = rev;
        self.cell_cache.clear();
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
        view.focused_key = self
            .focused_row()
            .and_then(|r| view.entry_index_at_row(r))
            .map(|e| view.snapshot.entry_key(e));
        let top = self.top_visible_row();
        view.top_anchor_key = view
            .entry_index_at_row(top)
            .map(|e| view.snapshot.entry_key(e));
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
        if (mask & LVIF_TEXT) != Default::default() && !disp.item.pszText.is_null() {
            let src = match disp.item.iSubItem {
                0 => &cached.name_z,
                1 => &cached.date_z,
                2 => &cached.type_z,
                3 => &cached.size_z,
                4 => &cached.folder_z,
                _ => return,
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
            let is_cut = if !cut_paths.is_empty()
                && let Some(v) = view
                && let Some(ei) = v.entry_index_at_row(row)
                && matches!(v.location, Location::FsPath(_))
            {
                let full_z = v.snapshot.entry_full_path(ei).to_wide_z();
                cut_paths.contains(&full_z)
            } else {
                false
            };

            if is_selected {
                cd.clrTextBk = if list_has_focus {
                    theme.palette.selection
                } else {
                    theme.palette.inactive_selection
                };
                cd.clrText = if is_cut {
                    theme.palette.secondary
                } else if list_has_focus {
                    theme.palette.selection_text
                } else {
                    theme.palette.text
                };
            } else {
                cd.clrTextBk = theme.palette.page;
                cd.clrText = if is_cut {
                    theme.palette.disabled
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
                    Some(LPARAM(LVIS_FOCUSED.0 as isize)),
                )
                .0 as u32
            };
            if (state & LVIS_FOCUSED.0) != 0 && list_has_focus {
                let rc = cd.nmcd.rc;
                if rc.right > rc.left && rc.bottom > rc.top {
                    unsafe {
                        let _ = FrameRect(cd.nmcd.hdc, &rc, theme.brush_focus);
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
        if is_this_pc && name_u16.len() >= 2 && name_u16[1] == b':' as u16 {
            let letter = (name_u16[0] as u8 as char).to_ascii_uppercase();
            let disp = format!("Local Disk ({letter}:)");
            name_z.extend(disp.encode_utf16());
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
            if let Some((tname, _)) = icon_cache.get(&cache_key, dpi) {
                let icon_i = self
                    .icon_indices
                    .get(&cache_key)
                    .copied()
                    .unwrap_or(self.folder_icon_idx);
                let t = if tname.is_empty() {
                    "Local Disk"
                } else {
                    tname
                };
                (t.encode_utf16().chain(Some(0)).collect(), icon_i)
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
                if let Some((tname, _)) = icon_cache.get(&cache_key, dpi) {
                    let icon_i = self
                        .icon_indices
                        .get(&cache_key)
                        .copied()
                        .unwrap_or(self.folder_icon_idx);
                    (tname.encode_utf16().chain(Some(0)).collect(), icon_i)
                } else {
                    jobs.request_icon_path(&cache_key, &full_path, true, dpi);
                    (
                        "File folder\0".encode_utf16().collect(),
                        self.folder_icon_idx,
                    )
                }
            } else if let Some((tname, _)) = icon_cache.get("<DIR>", dpi) {
                let icon_i = self
                    .icon_indices
                    .get("<DIR>")
                    .copied()
                    .unwrap_or(self.folder_icon_idx);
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
            if let Some((tname, _)) = icon_cache.get(&lookup_key, dpi) {
                let icon_i = self
                    .icon_indices
                    .get(&lookup_key)
                    .copied()
                    .unwrap_or(self.file_icon_idx);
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

        let size_z = if rec.is_dir() {
            vec![0]
        } else {
            format_size_kb_z(rec.size)
        };

        let rel_u16 = view.snapshot.entry_rel_dir(ei);
        let mut folder_z = Vec::with_capacity(rel_u16.len() + 1);
        folder_z.extend_from_slice(rel_u16);
        folder_z.push(0);

        self.cell_cache.insert(
            row,
            CachedRowDisplay {
                name_z,
                date_z,
                type_z,
                size_z,
                folder_z,
                icon_idx,
            },
        );
    }
}

impl Drop for ListViewController {
    fn drop(&mut self) {
        if !self.image_list.is_invalid() {
            unsafe {
                let _ = ImageList_Destroy(Some(self.image_list));
            }
        }
    }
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

fn add_centered_icon(il: HIMAGELIST, icon: HICON, slot_w: i32, slot_h: i32, icon_size: i32) -> i32 {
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

fn add_generic_icon(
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
    pub selected_rows: Vec<usize>,
    pub focused_row: Option<usize>,
    pub ensure_visible_row: Option<usize>,
}

pub fn build_selection_sync_plan(view: &CommittedView) -> SelectionSyncPlan {
    let mut selected_rows = Vec::new();
    let mut focused_row: Option<usize> = None;
    let mut anchor_row: Option<usize> = None;
    for (row_idx, &entry_idx) in view.ordered_indices.iter().enumerate() {
        let key = view.snapshot.entry_key(entry_idx as usize);
        if view.selected_keys.contains(&key) {
            selected_rows.push(row_idx);
        }
        if view.focused_key.as_ref() == Some(&key) {
            focused_row = Some(row_idx);
        }
        if view.top_anchor_key.as_ref() == Some(&key) {
            anchor_row = Some(row_idx);
        }
    }
    SelectionSyncPlan {
        selected_rows,
        focused_row,
        ensure_visible_row: anchor_row.or(focused_row),
    }
}

pub fn apply_sort_header(hwnd: HWND, sort: SortSpec) {
    let hdr_raw = unsafe { SendMessageW(hwnd, LVM_GETHEADER, None, None).0 };
    if hdr_raw == 0 {
        return;
    }
    let hdr = HWND(hdr_raw as *mut _);
    let active_col = match sort.column {
        SortColumn::Name => 0,
        SortColumn::DateModified => 1,
        SortColumn::Type => 2,
        SortColumn::Size => 3,
        SortColumn::Folder => 4,
    };
    let arrow = match sort.direction {
        SortDirection::Ascending => HDF_SORTUP,
        SortDirection::Descending => HDF_SORTDOWN,
    };
    for col in 0..5i32 {
        let mut item = HDITEMW {
            mask: HDI_FORMAT,
            ..Default::default()
        };
        unsafe {
            let got = SendMessageW(
                hdr,
                0x120B,
                Some(WPARAM(col as usize)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
            if got.0 != 0 {
                item.fmt.0 &= !(HDF_SORTUP.0 | HDF_SORTDOWN.0);
                if col == active_col {
                    item.fmt.0 |= arrow.0;
                }
                SendMessageW(
                    hdr,
                    0x120C,
                    Some(WPARAM(col as usize)),
                    Some(LPARAM(&item as *const _ as isize)),
                );
            }
        }
    }
}

pub fn apply_column_widths(hwnd: HWND, widths: &[i32; 5]) {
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
        for &row_idx in &plan.selected_rows {
            SendMessageW(
                hwnd,
                LVM_SETITEMSTATE,
                Some(WPARAM(row_idx)),
                Some(LPARAM(&sel_item as *const _ as isize)),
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
            is_streaming: false,
            is_dirty: false,
        };

        let plan = build_selection_sync_plan(&view);
        assert_eq!(plan.selected_rows, vec![1, 2]);
        assert_eq!(plan.focused_row, Some(1));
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
}
