use crate::fs::drives::{DriveInfo, eject_allowed, this_pc_row_text};
use crate::fs::thumbs::{THUMB_EDGE, THUMB_SLOT_CAP, ThumbSlotTable};
use crate::jobs::{IconCache, JobRuntime};
use crate::model::location::{Location, WidePath};
use crate::model::sort::{SortColumn, SortDirection, SortSpec, natural_cmp_u16};
use crate::model::tab::CommittedView;
use crate::settings::FolderViewMode;
use crate::ui::theme::ThemeResources;
use std::collections::{HashMap, HashSet};
use windows::Win32::Foundation::{
    FILETIME, HINSTANCE, HWND, LPARAM, POINT, RECT, SYSTEMTIME, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DT_CENTER, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW,
    ETO_OPAQUE, ExtTextOutW, FrameRect, GetDC, HGDIOBJ, InvalidateRect, PatBlt, ReleaseDC,
    SelectObject, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT, WHITENESS,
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
    ImageList_Replace, LIST_VIEW_ITEM_STATE_FLAGS, LVCF_FMT, LVCF_SUBITEM, LVCF_TEXT, LVCF_WIDTH,
    LVCFMT_LEFT, LVCFMT_RIGHT, LVCOLUMNW, LVHITTESTINFO, LVIF_IMAGE, LVIF_TEXT, LVIR_BOUNDS,
    LVIR_LABEL, LVIS_FOCUSED, LVIS_SELECTED, LVITEMW, LVM_ENSUREVISIBLE, LVM_GETCOUNTPERPAGE,
    LVM_GETHEADER, LVM_GETITEMCOUNT, LVM_GETITEMRECT, LVM_GETITEMSTATE, LVM_GETNEXTITEM,
    LVM_GETTOPINDEX, LVM_HITTEST, LVM_INSERTCOLUMNW, LVM_REDRAWITEMS, LVM_SCROLL, LVM_SETCOLUMNW,
    LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETIMAGELIST, LVM_SETITEMCOUNT,
    LVM_SETITEMSTATE, LVNI_FOCUSED, LVNI_SELECTED, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT,
    LVS_OWNERDATA, LVS_REPORT, LVS_SHAREIMAGELISTS, LVS_SHOWSELALWAYS, LVSICF_NOINVALIDATEALL,
    LVSICF_NOSCROLL, LVSIL_NORMAL, LVSIL_SMALL, NMLVCACHEHINT, NMLVCUSTOMDRAW, NMLVDISPINFOW,
    NMLVFINDITEMW, NMLVODSTATECHANGE, WC_LISTVIEWW,
};
use windows::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SMALLICON, SHGFI_USEFILEATTRIBUTES,
    SHGetFileInfoW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DI_MASK, DI_NORMAL, DestroyIcon, DrawIconEx, GetClientRect, GetScrollInfo,
    GetWindowRect, HICON, SB_HORZ, SB_LEFT, SB_TOP, SB_VERT, SCROLLINFO, SIF_PAGE, SIF_POS,
    SendMessageW, WM_HSCROLL, WM_SETFONT, WM_VSCROLL, WS_CHILD, WS_CLIPSIBLINGS, WS_TABSTOP,
    WS_VISIBLE,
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
    large_image_list: HIMAGELIST,
    icon_indices: HashMap<String, i32>,
    folder_icon_idx: i32,
    file_icon_idx: i32,
    cell_cache: HashMap<usize, CachedRowDisplay>,
    cache_rev: u64,
    pub col_widths: [i32; 5],
    pub visible_cols: [bool; 5],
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
            large_image_list: HIMAGELIST::default(),
            icon_indices: HashMap::new(),
            folder_icon_idx: 0,
            file_icon_idx: 1,
            cell_cache: HashMap::with_capacity(256),
            cache_rev: 0,
            col_widths: [320, 190, 175, 110, 0],
            visible_cols: [true, true, true, true, false],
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
        if self.view_mode == FolderViewMode::List {
            let list_w = compute_list_column_width(total_width_px, dpi);
            self.visible_cols = [true, false, false, false, false];
            self.col_widths = [list_w, 0, 0, 0, 0];
            return self.col_widths;
        }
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

    pub fn sync_column_headers(&mut self, is_recycle_bin: bool) {
        if self.headers_for_recycle == is_recycle_bin {
            return;
        }
        self.headers_for_recycle = is_recycle_bin;
        let date_title = if is_recycle_bin {
            "Date deleted"
        } else {
            "Date modified"
        };
        let folder_title = if is_recycle_bin {
            "Original location"
        } else {
            "Folder"
        };
        for (idx, title) in [(1usize, date_title), (4usize, folder_title)] {
            let mut title_w: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
            let col = LVCOLUMNW {
                mask: LVCF_TEXT,
                pszText: windows::core::PWSTR(title_w.as_mut_ptr()),
                ..Default::default()
            };
            unsafe {
                SendMessageW(
                    self.hwnd,
                    LVM_SETCOLUMNW,
                    Some(WPARAM(idx)),
                    Some(LPARAM(&col as *const _ as isize)),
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
                    Some(LPARAM((LVIS_FOCUSED.0 | LVIS_SELECTED.0) as isize)),
                )
                .0 as u32
            };
            let is_focused = (state & LVIS_FOCUSED.0) != 0;
            let is_selected = (state & LVIS_SELECTED.0) != 0;
            if is_focused && list_has_focus {
                let rc = cd.nmcd.rc;
                if rc.right > rc.left && rc.bottom > rc.top {
                    unsafe {
                        let _ = FrameRect(cd.nmcd.hdc, &rc, theme.brush_focus);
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
                        SetTextColor(cd.nmcd.hdc, theme.palette.warm_accent);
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

        let size_z = if let Some(space) = this_pc_space {
            if space.is_empty() {
                vec![0]
            } else {
                space.encode_utf16().chain(Some(0)).collect()
            }
        } else if rec.is_dir() {
            vec![0]
        } else {
            format_size_kb_z(rec.size)
        };
        let type_z = if let Some(kind) = this_pc_kind {
            kind.encode_utf16().chain(Some(0)).collect()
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
        if !self.large_image_list.is_invalid() {
            unsafe {
                let _ = ImageList_Destroy(Some(self.large_image_list));
            }
        }
    }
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
    pub top_anchor_row: Option<usize>,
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
        top_anchor_row: anchor_row,
        ensure_visible_row: if anchor_row.is_none() || view.keep_focused_visible {
            focused_row
        } else {
            None
        },
    }
}

pub fn build_selection_only_plan(view: &CommittedView) -> SelectionSyncPlan {
    let mut selected_rows = Vec::new();
    let mut focused_row: Option<usize> = None;
    for (row_idx, &entry_idx) in view.ordered_indices.iter().enumerate() {
        let key = view.snapshot.entry_key(entry_idx as usize);
        if view.selected_keys.contains(&key) {
            selected_rows.push(row_idx);
        }
        if view.focused_key.as_ref() == Some(&key) {
            focused_row = Some(row_idx);
        }
    }
    SelectionSyncPlan {
        selected_rows,
        focused_row,
        top_anchor_row: None,
        ensure_visible_row: None,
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

pub fn compute_list_column_width(total_width_px: i32, dpi: u32) -> i32 {
    let scale = |dip: i32| -> i32 { (dip * dpi as i32) / 96 };
    let min_w = scale(180);
    let target_w = scale(260);
    let max_w = (total_width_px - scale(24)).max(min_w);
    target_w.clamp(min_w, max_w)
}

pub fn apply_column_widths(hwnd: HWND, widths: &[i32; 5]) {
    if widths[1..].iter().all(|&w| w == 0) {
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
    fn live_listview_shrunk_viewport_keeps_focused_row_visible_and_respects_scrolled_away_focus() {
        use windows::Win32::UI::WindowsAndMessaging::MoveWindow;

        let host = LiveListViewHarness::new(640, 150);
        apply_virtual_count_and_selection(host.ctrl.hwnd, 190, true, true, None);

        // With ~4 rows visible, row 75 at top would put row 85 below the viewport,
        // so keep_focused_visible safety net ensures row 85 is visible.
        let shrunk_plan = SelectionSyncPlan {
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
}
