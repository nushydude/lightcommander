use crate::fs::drives::DriveInfo;
use crate::fs::tree_loader::{TREE_MAX_MATERIALIZED_NODES, TreeChildrenResult};
use crate::jobs::JobRuntime;
use crate::model::location::{Location, WidePath};
use crate::settings::PinEntry;
use crate::shell::file_ops::strip_extended_prefix_string;
use crate::ui::listview::{add_centered_icon, add_generic_icon};
use crate::ui::theme::{ThemeKind, ThemeResources, apply_control_theme};
use std::collections::{HashMap, HashSet};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, ClientToScreen, CreateBitmap, CreateCompatibleDC,
    CreateDIBSection, DIB_RGB_COLORS, DT_CENTER, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject,
    DrawTextW, FillRect, GetDC, HGDIOBJ, InvalidateRect, PatBlt, ReleaseDC, SelectObject,
    SetBkMode, SetTextColor, TRANSPARENT, WHITENESS,
};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows::Win32::UI::Controls::{
    CDDS_ITEMPOSTPAINT, CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDRF_DODEFAULT, CDRF_NEWFONT,
    CDRF_NOTIFYITEMDRAW, CDRF_NOTIFYPOSTPAINT, HIMAGELIST, HTREEITEM, ILC_COLOR32, ILC_MASK,
    ImageList_Add, ImageList_Create, ImageList_Destroy, NMTREEVIEWW, NMTVCUSTOMDRAW, TV_FIRST,
    TVE_COLLAPSE, TVE_COLLAPSERESET, TVE_EXPAND, TVGN_CARET, TVGN_CHILD, TVGN_DROPHILITE,
    TVGN_NEXT, TVHITTESTINFO, TVHT_ONITEMBUTTON, TVI_LAST, TVI_ROOT, TVIF_CHILDREN, TVIF_IMAGE,
    TVIF_PARAM, TVIF_SELECTEDIMAGE, TVIF_STATE, TVIF_TEXT, TVINSERTSTRUCTW, TVIS_BOLD, TVIS_CUT,
    TVIS_EXPANDED, TVITEMEXW, TVITEMW, TVM_DELETEITEM, TVM_ENSUREVISIBLE, TVM_EXPAND,
    TVM_GETITEMRECT, TVM_GETNEXTITEM, TVM_HITTEST, TVM_INSERTITEMW, TVM_SELECTITEM, TVM_SETBKCOLOR,
    TVM_SETEXTENDEDSTYLE, TVM_SETIMAGELIST, TVM_SETINDENT, TVM_SETINSERTMARK,
    TVM_SETINSERTMARKCOLOR, TVM_SETITEMHEIGHT, TVM_SETITEMW, TVM_SETTEXTCOLOR, TVS_EX_DOUBLEBUFFER,
    TVS_FULLROWSELECT, TVS_HASBUTTONS, TVS_LINESATROOT, TVS_NOHSCROLL, TVS_SHOWSELALWAYS,
    TVSIL_NORMAL, WC_TREEVIEWW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, HICON, HMENU, SendMessageW, WM_SETFONT, WS_CHILD, WS_CLIPSIBLINGS, WS_TABSTOP,
};
use windows::core::{PCWSTR, PWSTR};

pub const IDC_TREEVIEW: usize = 1002;
const TVIS_STATE_MASK_EXPANDED: u32 = TVIS_EXPANDED.0;

pub const TREE_ICON_THIS_PC: &str = "tree_special:this_pc";
pub const TREE_ICON_RECYCLE_BIN: &str = "tree_special:recycle_bin";

pub fn tree_path_icon_key(path: &WidePath) -> String {
    format!(
        "tree:{}",
        strip_extended_prefix_string(path).to_ascii_lowercase()
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeDropZone {
    PinSlot {
        slot: usize,
        anchor_hitem: isize,
        after: bool,
    },
    FolderRow {
        path: WidePath,
        hitem: isize,
    },
}

/// Computes the target insertion index after removing `source_idx` when reordering a pin to
/// `drop_slot` (`0..=len`). Returns `None` when the move is a no-op or out of range.
pub fn compute_pin_reorder(len: usize, source_idx: usize, drop_slot: usize) -> Option<usize> {
    if len <= 1 || source_idx >= len || drop_slot > len {
        return None;
    }
    if drop_slot == source_idx || drop_slot == source_idx + 1 {
        return None;
    }
    Some(if drop_slot > source_idx {
        drop_slot - 1
    } else {
        drop_slot
    })
}

/// Inserts or repositions `folder_paths` into `pins` at `drop_slot` (or at the end when `None`).
/// Duplicate folders (case-insensitive) move their existing entry to the target slot rather than
/// creating duplicates. Returns `true` if `pins` changed.
pub fn apply_pin_folder_drop(
    pins: &mut Vec<PinEntry>,
    folder_paths: &[WidePath],
    drop_slot: Option<usize>,
) -> bool {
    if folder_paths.is_empty() {
        return false;
    }
    let before = pins.clone();
    let mut insert_at = drop_slot.unwrap_or(pins.len()).min(pins.len());
    let mut seen_in_batch = HashSet::new();

    for wp in folder_paths {
        let path_str = wp.to_string_lossy();
        if path_str.is_empty() {
            continue;
        }
        let key = path_str.to_ascii_lowercase();
        if !seen_in_batch.insert(key) {
            continue;
        }
        if let Some(existing_idx) = pins
            .iter()
            .position(|pin| pin.path.eq_ignore_ascii_case(&path_str))
        {
            let entry = pins.remove(existing_idx);
            if existing_idx < insert_at {
                insert_at = insert_at.saturating_sub(1);
            }
            let clamped = insert_at.min(pins.len());
            pins.insert(clamped, entry);
            insert_at = clamped + 1;
        } else {
            let clamped = insert_at.min(pins.len());
            pins.insert(
                clamped,
                PinEntry {
                    label: wp.display_name(),
                    path: path_str,
                },
            );
            insert_at = clamped + 1;
        }
    }

    *pins != before
}

#[derive(Clone, Debug)]
pub enum TreeNodeKind {
    PinnedHeader,
    Pin {
        index: usize,
        path: WidePath,
    },
    ThisPc,
    RecycleBin,
    Drive {
        path: WidePath,
    },
    Folder {
        path: WidePath,
    },
    More {
        parent_id: u64,
        dir: WidePath,
        offset: usize,
    },
}

#[derive(Clone, Debug)]
pub struct TreeNodeMeta {
    pub hitem: isize,
    pub kind: TreeNodeKind,
    pub children_loaded: bool,
    pub is_hidden: bool,
    pub icon_key: Option<String>,
}

pub struct TreeViewController {
    pub hwnd: HWND,
    image_list: HIMAGELIST,
    icon_size: i32,
    blank_icon_idx: i32,
    folder_icon_idx: i32,
    icon_indices: HashMap<String, i32>,
    next_node_id: u64,
    pub nodes: HashMap<u64, TreeNodeMeta>,
    pub hitem_to_id: HashMap<isize, u64>,
    pinned_header_hitem: isize,
    this_pc_hitem: isize,
    this_pc_id: u64,
    pin_hitems: Vec<isize>,
    drive_hitems: Vec<isize>,
    pub suppressing_sel: bool,
    pub active_location: Option<Location>,
    pub show_hidden: bool,
    pub show_protected_system: bool,
}

impl Drop for TreeViewController {
    fn drop(&mut self) {
        if !self.image_list.is_invalid() {
            unsafe {
                let _ = ImageList_Destroy(Some(self.image_list));
            }
        }
    }
}

impl TreeViewController {
    pub fn create(parent: HWND, hinst: HINSTANCE, row_h: i32, dpi: u32) -> Self {
        let cls: Vec<u16> = unsafe { WC_TREEVIEWW.as_wide() }
            .iter()
            .copied()
            .chain(Some(0))
            .collect();
        let style = WS_CHILD
            | WS_TABSTOP
            | WS_CLIPSIBLINGS
            | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                TVS_HASBUTTONS
                    | TVS_LINESATROOT
                    | TVS_SHOWSELALWAYS
                    | TVS_FULLROWSELECT
                    | TVS_NOHSCROLL,
            );
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(cls.as_ptr()),
                PCWSTR::null(),
                style,
                0,
                0,
                212,
                400,
                Some(parent),
                Some(HMENU(IDC_TREEVIEW as *mut _)),
                Some(hinst),
                None,
            )
            .expect("CreateWindowExW TreeView")
        };

        unsafe {
            SendMessageW(
                hwnd,
                TVM_SETEXTENDEDSTYLE,
                Some(WPARAM(TVS_EX_DOUBLEBUFFER as usize)),
                Some(LPARAM(TVS_EX_DOUBLEBUFFER as isize)),
            );
            SendMessageW(
                hwnd,
                TVM_SETITEMHEIGHT,
                Some(WPARAM(row_h.max(24) as usize)),
                None,
            );
        }

        let mut ctrl = Self {
            hwnd,
            image_list: HIMAGELIST::default(),
            icon_size: 16,
            blank_icon_idx: 0,
            folder_icon_idx: 1,
            icon_indices: HashMap::new(),
            next_node_id: 1,
            nodes: HashMap::new(),
            hitem_to_id: HashMap::new(),
            pinned_header_hitem: 0,
            this_pc_hitem: 0,
            this_pc_id: 0,
            pin_hitems: Vec::new(),
            drive_hitems: Vec::new(),
            suppressing_sel: false,
            active_location: None,
            show_hidden: false,
            show_protected_system: false,
        };
        ctrl.rebuild_image_list(dpi);
        ctrl.init_roots();
        ctrl
    }

    pub fn rebuild_image_list(&mut self, dpi: u32) {
        let icon_size = ((16 * dpi as i32) / 96).clamp(16, 48);
        self.icon_size = icon_size;
        let new_il =
            unsafe { ImageList_Create(icon_size, icon_size, ILC_COLOR32 | ILC_MASK, 24, 32) };
        if new_il.is_invalid() {
            return;
        }
        let blank_idx = add_transparent_icon(new_il, icon_size).max(0);
        let folder_idx = add_generic_icon(
            new_il,
            "folder",
            FILE_ATTRIBUTE_DIRECTORY.0,
            dpi,
            icon_size,
            icon_size,
            icon_size,
        )
        .max(0);
        unsafe {
            SendMessageW(
                self.hwnd,
                TVM_SETIMAGELIST,
                Some(WPARAM(TVSIL_NORMAL as usize)),
                Some(LPARAM(new_il.0)),
            );
            let indent = ((24 * dpi as i32) / 96).max(22);
            SendMessageW(
                self.hwnd,
                TVM_SETINDENT,
                Some(WPARAM(indent as usize)),
                None,
            );
            if !self.image_list.is_invalid() {
                let _ = ImageList_Destroy(Some(self.image_list));
            }
        }
        self.image_list = new_il;
        self.blank_icon_idx = blank_idx;
        self.folder_icon_idx = folder_idx;
        self.icon_indices.clear();

        for meta in self.nodes.values() {
            let idx = match meta.kind {
                TreeNodeKind::PinnedHeader | TreeNodeKind::More { .. } => self.blank_icon_idx,
                _ => self.folder_icon_idx,
            };
            set_tree_item_image(self.hwnd, meta.hitem, idx);
        }
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn register_resolved_icon(&mut self, key: &str, hicon: HICON) -> bool {
        if self.image_list.is_invalid() || hicon.0.is_null() {
            return false;
        }
        let idx = if let Some(&existing) = self.icon_indices.get(key) {
            existing
        } else {
            if self.icon_indices.len() >= 512 {
                return false;
            }
            let added = add_centered_icon(
                self.image_list,
                hicon,
                self.icon_size,
                self.icon_size,
                self.icon_size,
            );
            if added < 0 {
                return false;
            }
            self.icon_indices.insert(key.to_string(), added);
            added
        };

        let mut updated = false;
        for meta in self.nodes.values() {
            if meta.icon_key.as_deref() == Some(key) {
                set_tree_item_image(self.hwnd, meta.hitem, idx);
                updated = true;
            }
        }
        if updated {
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
        updated
    }

    pub fn collect_missing_icon_requests(&self) -> Vec<(String, String, bool)> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for meta in self.nodes.values() {
            let Some(ref key) = meta.icon_key else {
                continue;
            };
            if self.icon_indices.contains_key(key) || !seen.insert(key.clone()) {
                continue;
            }
            match &meta.kind {
                TreeNodeKind::ThisPc => out.push((key.clone(), "this_pc".to_string(), true)),
                TreeNodeKind::RecycleBin => {
                    out.push((key.clone(), "recycle_bin".to_string(), true))
                }
                TreeNodeKind::Pin { path, .. }
                | TreeNodeKind::Drive { path }
                | TreeNodeKind::Folder { path } => {
                    out.push((key.clone(), strip_extended_prefix_string(path), false));
                }
                TreeNodeKind::PinnedHeader | TreeNodeKind::More { .. } => {}
            }
        }
        out
    }

    fn init_roots(&mut self) {
        let hdr = self.insert_node_raw_with_icon(
            TVI_ROOT.0,
            TVI_LAST.0,
            "Pinned",
            0,
            false,
            true,
            false,
            None,
            TreeNodeKind::PinnedHeader,
        );
        self.pinned_header_hitem = hdr;

        let pc_h = self.insert_node_raw_with_icon(
            TVI_ROOT.0,
            TVI_LAST.0,
            "This PC",
            1,
            true,
            false,
            false,
            Some(TREE_ICON_THIS_PC.to_string()),
            TreeNodeKind::ThisPc,
        );
        let pc_id = *self.hitem_to_id.get(&pc_h).unwrap_or(&0);
        self.this_pc_id = pc_id;
        self.this_pc_hitem = pc_h;
        unsafe {
            SendMessageW(
                self.hwnd,
                TVM_EXPAND,
                Some(WPARAM(TVE_EXPAND.0 as usize)),
                Some(LPARAM(pc_h)),
            );
        }
        self.insert_node_raw_with_icon(
            TVI_ROOT.0,
            TVI_LAST.0,
            "Recycle Bin",
            0,
            false,
            false,
            false,
            Some(TREE_ICON_RECYCLE_BIN.to_string()),
            TreeNodeKind::RecycleBin,
        );
    }

    pub fn set_visibility(&mut self, show_hidden: bool, show_protected_system: bool) {
        self.show_hidden = show_hidden;
        self.show_protected_system = show_protected_system;
    }

    pub fn apply_theme(&self, theme: &ThemeResources, row_h: i32) {
        if theme.palette.kind != ThemeKind::HighContrast {
            apply_control_theme(self.hwnd, theme.palette.kind == ThemeKind::Dark);
        }
        unsafe {
            SendMessageW(
                self.hwnd,
                WM_SETFONT,
                Some(WPARAM(theme.font_body.0 as usize)),
                Some(LPARAM(1)),
            );
            SendMessageW(
                self.hwnd,
                TVM_SETITEMHEIGHT,
                Some(WPARAM(row_h.max(24) as usize)),
                None,
            );
            SendMessageW(
                self.hwnd,
                TVM_SETBKCOLOR,
                Some(WPARAM(0)),
                Some(LPARAM(theme.palette.tree_bg.0 as isize)),
            );
            SendMessageW(
                self.hwnd,
                TVM_SETTEXTCOLOR,
                Some(WPARAM(0)),
                Some(LPARAM(theme.palette.text.0 as isize)),
            );
            let _ = TV_FIRST;
        }
    }

    pub fn set_pins(&mut self, pins: &[PinEntry]) {
        self.suppressing_sel = true;
        let old_pins: Vec<isize> = std::mem::take(&mut self.pin_hitems);
        for h in old_pins {
            self.remove_subtree_records(h);
            unsafe {
                SendMessageW(self.hwnd, TVM_DELETEITEM, None, Some(LPARAM(h)));
            }
        }

        // Insert pins right after PinnedHeader (before This PC)
        let mut insert_after = self.pinned_header_hitem;
        for (idx, pin) in pins.iter().enumerate() {
            let wp = WidePath::from_str_lossless(&pin.path);
            let icon_key = tree_path_icon_key(&wp);
            let h = self.insert_node_raw_with_icon(
                TVI_ROOT.0,
                insert_after,
                &pin.label,
                0,
                false,
                false,
                false,
                Some(icon_key),
                TreeNodeKind::Pin {
                    index: idx,
                    path: wp,
                },
            );
            self.pin_hitems.push(h);
            insert_after = h;
        }
        self.suppressing_sel = false;
    }

    pub fn set_drives(&mut self, drives: &[DriveInfo]) {
        self.suppressing_sel = true;
        let old_drives: Vec<isize> = std::mem::take(&mut self.drive_hitems);
        for h in old_drives {
            self.remove_subtree_records(h);
            unsafe {
                SendMessageW(self.hwnd, TVM_DELETEITEM, None, Some(LPARAM(h)));
            }
        }
        for d in drives {
            let icon_key = tree_path_icon_key(&d.root);
            let h = self.insert_node_raw_with_icon(
                self.this_pc_hitem,
                TVI_LAST.0,
                &d.tree_label(),
                1,
                false,
                false,
                false,
                Some(icon_key),
                TreeNodeKind::Drive {
                    path: d.root.clone(),
                },
            );
            self.drive_hitems.push(h);
        }
        if let Some(meta) = self.nodes.get_mut(&self.this_pc_id) {
            meta.children_loaded = true;
        }
        unsafe {
            SendMessageW(
                self.hwnd,
                TVM_EXPAND,
                Some(WPARAM(TVE_EXPAND.0 as usize)),
                Some(LPARAM(self.this_pc_hitem)),
            );
        }
        self.suppressing_sel = false;
    }

    pub fn set_active_location(&mut self, loc: &Location) {
        self.active_location = Some(loc.clone());
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn handle_expanding(&mut self, nmtv: &NMTREEVIEWW, jobs: &JobRuntime) -> isize {
        let hitem = nmtv.itemNew.hItem.0;
        let Some(&node_id) = self.hitem_to_id.get(&hitem) else {
            return 0;
        };
        if nmtv.action == TVE_EXPAND {
            let Some(meta) = self.nodes.get(&node_id).cloned() else {
                return 0;
            };
            if meta.children_loaded {
                return 0;
            }
            match meta.kind {
                TreeNodeKind::Drive { path } | TreeNodeKind::Folder { path }
                    if self.nodes.len() < TREE_MAX_MATERIALIZED_NODES =>
                {
                    jobs.spawn_tree_children_with_visibility(
                        node_id,
                        path,
                        0,
                        self.show_hidden,
                        self.show_protected_system,
                    );
                }
                _ => {}
            }
        }
        0
    }

    pub fn handle_expanded(&mut self, nmtv: &NMTREEVIEWW) {
        if nmtv.action == TVE_COLLAPSE {
            let hitem = nmtv.itemNew.hItem.0;
            let Some(&node_id) = self.hitem_to_id.get(&hitem) else {
                return;
            };
            let is_drive_or_folder = matches!(
                self.nodes.get(&node_id).map(|m| &m.kind),
                Some(TreeNodeKind::Drive { .. } | TreeNodeKind::Folder { .. })
            );
            if is_drive_or_folder {
                // Forget collapsed subtree nodes to keep tree bounded (SPEC §5.8)
                self.delete_children_of(hitem);
                if let Some(meta) = self.nodes.get_mut(&node_id) {
                    meta.children_loaded = false;
                }
                self.set_cchildren(hitem, 1);
            }
        }
    }

    pub fn handle_children_loaded(&mut self, res: TreeChildrenResult) {
        let Some(parent_meta) = self.nodes.get(&res.node_id).cloned() else {
            return;
        };
        let dir = match &parent_meta.kind {
            TreeNodeKind::Drive { path, .. } | TreeNodeKind::Folder { path } => path.clone(),
            _ => return,
        };

        self.suppressing_sel = true;
        // Remove existing `More…` placeholder child if paginating
        self.remove_more_child(parent_meta.hitem);

        if res.children.is_empty() && res.offset == 0 {
            self.set_cchildren(parent_meta.hitem, 0);
        } else {
            for child in res.children {
                if self.nodes.len() >= TREE_MAX_MATERIALIZED_NODES {
                    break;
                }
                let cchildren = if child.is_name_surrogate { 0 } else { 1 };
                let icon_key = if child.has_custom_icon {
                    Some(tree_path_icon_key(&child.path))
                } else {
                    None
                };
                self.insert_node_raw_with_icon(
                    parent_meta.hitem,
                    TVI_LAST.0,
                    &child.name,
                    cchildren,
                    false,
                    false,
                    child.is_hidden,
                    icon_key,
                    TreeNodeKind::Folder { path: child.path },
                );
            }
            if res.has_more && self.nodes.len() < TREE_MAX_MATERIALIZED_NODES {
                self.insert_node_raw_with_icon(
                    parent_meta.hitem,
                    TVI_LAST.0,
                    "More…",
                    0,
                    false,
                    false,
                    false,
                    None,
                    TreeNodeKind::More {
                        parent_id: res.node_id,
                        dir,
                        offset: res.next_offset,
                    },
                );
            }
            self.set_cchildren(parent_meta.hitem, 1);
            unsafe {
                SendMessageW(
                    self.hwnd,
                    TVM_EXPAND,
                    Some(WPARAM(TVE_EXPAND.0 as usize)),
                    Some(LPARAM(parent_meta.hitem)),
                );
            }
        }
        if let Some(meta) = self.nodes.get_mut(&res.node_id) {
            meta.children_loaded = true;
        }
        self.suppressing_sel = false;
    }

    pub fn node_by_hitem(&self, hitem: isize) -> Option<&TreeNodeMeta> {
        self.hitem_to_id
            .get(&hitem)
            .and_then(|id| self.nodes.get(id))
    }

    pub fn focused_item_screen_rect(&self) -> Option<(HTREEITEM, RECT)> {
        let hitem_raw = unsafe {
            SendMessageW(
                self.hwnd,
                TVM_GETNEXTITEM,
                Some(WPARAM(TVGN_CARET as usize)),
                Some(LPARAM(0)),
            )
            .0
        };
        if hitem_raw == 0 {
            return None;
        }
        let mut rc = RECT::default();
        let ok = unsafe {
            std::ptr::write_unaligned(&mut rc as *mut RECT as *mut isize, hitem_raw);
            SendMessageW(
                self.hwnd,
                TVM_GETITEMRECT,
                Some(WPARAM(1)), // text rect only
                Some(LPARAM(&mut rc as *mut _ as isize)),
            )
            .0 != 0
        };
        if !ok {
            return None;
        }
        let mut tl = POINT {
            x: rc.left,
            y: rc.top,
        };
        let mut br = POINT {
            x: rc.right,
            y: rc.bottom,
        };
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut tl);
            let _ = ClientToScreen(self.hwnd, &mut br);
        }
        Some((
            HTREEITEM(hitem_raw),
            RECT {
                left: tl.x,
                top: tl.y,
                right: br.x,
                bottom: br.y,
            },
        ))
    }

    pub fn hit_test_location(&self, client_x: i32, client_y: i32) -> Option<Location> {
        let mut ht = TVHITTESTINFO {
            pt: POINT {
                x: client_x,
                y: client_y,
            },
            ..Default::default()
        };
        unsafe {
            SendMessageW(
                self.hwnd,
                TVM_HITTEST,
                None,
                Some(LPARAM(&mut ht as *mut _ as isize)),
            );
        }
        if ht.hItem.0 == 0 || (ht.flags & TVHT_ONITEMBUTTON) != Default::default() {
            return None;
        }
        let meta = self.node_by_hitem(ht.hItem.0)?;
        match &meta.kind {
            TreeNodeKind::Pin { path, .. }
            | TreeNodeKind::Drive { path }
            | TreeNodeKind::Folder { path } => Some(Location::FsPath(path.clone())),
            TreeNodeKind::ThisPc => Some(Location::ThisPc),
            TreeNodeKind::RecycleBin => Some(Location::RecycleBin),
            TreeNodeKind::PinnedHeader | TreeNodeKind::More { .. } => None,
        }
    }

    fn item_rect(&self, hitem: isize) -> Option<RECT> {
        if hitem == 0 {
            return None;
        }
        let mut rc = RECT::default();
        let ok = unsafe {
            std::ptr::write_unaligned(&mut rc as *mut RECT as *mut isize, hitem);
            SendMessageW(
                self.hwnd,
                TVM_GETITEMRECT,
                Some(WPARAM(0)),
                Some(LPARAM(&mut rc as *mut _ as isize)),
            )
            .0 != 0
        };
        ok.then_some(rc)
    }

    pub fn set_insert_mark(&self, hitem: isize, after: bool, color: COLORREF) {
        unsafe {
            SendMessageW(
                self.hwnd,
                TVM_SETINSERTMARKCOLOR,
                None,
                Some(LPARAM(color.0 as isize)),
            );
            SendMessageW(
                self.hwnd,
                TVM_SETINSERTMARK,
                Some(WPARAM(usize::from(after))),
                Some(LPARAM(hitem)),
            );
        }
    }

    pub fn clear_insert_mark(&self) {
        unsafe {
            SendMessageW(
                self.hwnd,
                TVM_SETINSERTMARK,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            );
        }
    }

    pub fn set_drop_highlight(&self, hitem: isize) {
        unsafe {
            SendMessageW(
                self.hwnd,
                TVM_SELECTITEM,
                Some(WPARAM(TVGN_DROPHILITE as usize)),
                Some(LPARAM(hitem)),
            );
        }
    }

    pub fn clear_drop_highlight(&self) {
        self.set_drop_highlight(0);
    }

    /// Resolves the pin insertion slot `(slot, anchor_hitem, after)` for dragging an existing
    /// pin vertically inside the TreeView.
    pub fn pin_reorder_slot_at_client_y(&self, client_y: i32) -> Option<(usize, isize, bool)> {
        if self.pin_hitems.is_empty() {
            return None;
        }
        for (idx, &hitem) in self.pin_hitems.iter().enumerate() {
            let Some(rc) = self.item_rect(hitem) else {
                continue;
            };
            let mid = (rc.top + rc.bottom) / 2;
            if client_y < mid {
                return Some((idx, hitem, false));
            }
        }
        let last = *self.pin_hitems.last()?;
        Some((self.pin_hitems.len(), last, true))
    }

    /// Distinguishes dropping onto the Pinned header / pin gaps (pinning or reordering a folder)
    /// from dropping onto a pin, drive, or folder row body (copy/move/link into that folder).
    pub fn hit_test_drop_zone(&self, client_x: i32, client_y: i32) -> Option<TreeDropZone> {
        let mut ht = TVHITTESTINFO {
            pt: POINT {
                x: client_x,
                y: client_y,
            },
            ..Default::default()
        };
        unsafe {
            SendMessageW(
                self.hwnd,
                TVM_HITTEST,
                None,
                Some(LPARAM(&mut ht as *mut _ as isize)),
            );
        }
        if ht.hItem.0 == 0 || (ht.flags & TVHT_ONITEMBUTTON) != Default::default() {
            return None;
        }
        let meta = self.node_by_hitem(ht.hItem.0)?;
        match &meta.kind {
            TreeNodeKind::PinnedHeader => {
                if let Some(&first_pin) = self.pin_hitems.first() {
                    Some(TreeDropZone::PinSlot {
                        slot: 0,
                        anchor_hitem: first_pin,
                        after: false,
                    })
                } else {
                    Some(TreeDropZone::PinSlot {
                        slot: 0,
                        anchor_hitem: self.pinned_header_hitem,
                        after: true,
                    })
                }
            }
            TreeNodeKind::Pin { index, path } => {
                if let Some(rc) = self.item_rect(ht.hItem.0) {
                    let row_h = (rc.bottom - rc.top).max(1);
                    let edge_band = (row_h / 4).clamp(4, 8);
                    if client_y < rc.top + edge_band {
                        return Some(TreeDropZone::PinSlot {
                            slot: *index,
                            anchor_hitem: ht.hItem.0,
                            after: false,
                        });
                    }
                    if client_y >= rc.bottom - edge_band {
                        return Some(TreeDropZone::PinSlot {
                            slot: *index + 1,
                            anchor_hitem: ht.hItem.0,
                            after: true,
                        });
                    }
                }
                Some(TreeDropZone::FolderRow {
                    path: path.clone(),
                    hitem: ht.hItem.0,
                })
            }
            TreeNodeKind::Drive { path } | TreeNodeKind::Folder { path } => {
                Some(TreeDropZone::FolderRow {
                    path: path.clone(),
                    hitem: ht.hItem.0,
                })
            }
            TreeNodeKind::ThisPc | TreeNodeKind::RecycleBin | TreeNodeKind::More { .. } => None,
        }
    }

    pub fn find_node_hitem_for_path(&self, target: &WidePath) -> Option<isize> {
        // Prefer an expanded Drive/Folder node over a Pin shortcut when syncing.
        for meta in self.nodes.values() {
            if let TreeNodeKind::Drive { path } | TreeNodeKind::Folder { path } = &meta.kind
                && path == target
            {
                return Some(meta.hitem);
            }
        }
        for meta in self.nodes.values() {
            if let TreeNodeKind::Pin { path, .. } = &meta.kind
                && path == target
            {
                return Some(meta.hitem);
            }
        }
        None
    }

    pub fn select_and_reveal_hitem(&mut self, hitem: isize) {
        if hitem == 0 {
            return;
        }
        self.suppressing_sel = true;
        unsafe {
            SendMessageW(
                self.hwnd,
                TVM_SELECTITEM,
                Some(WPARAM(TVGN_CARET as usize)),
                Some(LPARAM(hitem)),
            );
            SendMessageW(self.hwnd, TVM_ENSUREVISIBLE, None, Some(LPARAM(hitem)));
        }
        self.suppressing_sel = false;
    }

    pub fn handle_custom_draw(&self, cd: &mut NMTVCUSTOMDRAW, theme: &ThemeResources) -> isize {
        let stage = cd.nmcd.dwDrawStage;
        if stage == CDDS_PREPAINT {
            return CDRF_NOTIFYITEMDRAW as isize;
        }
        if stage == CDDS_ITEMPREPAINT {
            let hitem = cd.nmcd.dwItemSpec as isize;
            let meta = self.node_by_hitem(hitem);
            let is_header = matches!(meta.map(|m| &m.kind), Some(TreeNodeKind::PinnedHeader));
            let is_active = meta.is_some_and(|m| self.is_node_active(&m.kind));
            let is_hidden = meta.is_some_and(|m| m.is_hidden);

            if is_header {
                cd.clrText = theme.palette.secondary;
                cd.clrTextBk = theme.palette.tree_bg;
                return (CDRF_NEWFONT | CDRF_NOTIFYPOSTPAINT) as isize;
            }
            if is_active {
                cd.clrText = theme.palette.on_highlight(if is_hidden {
                    theme.palette.secondary
                } else {
                    theme.palette.text
                });
                cd.clrTextBk = theme.palette.selection;
            } else {
                cd.clrText = if is_hidden {
                    theme.palette.secondary
                } else {
                    theme.palette.text
                };
                cd.clrTextBk = theme.palette.tree_bg;
            }
            return (CDRF_NEWFONT | CDRF_NOTIFYPOSTPAINT) as isize;
        }
        if stage == CDDS_ITEMPOSTPAINT {
            let hitem = cd.nmcd.dwItemSpec as isize;
            let meta = self.node_by_hitem(hitem);
            let mut item_rc = RECT::default();
            let have_rect = unsafe {
                std::ptr::write_unaligned(&mut item_rc as *mut RECT as *mut isize, hitem);
                SendMessageW(
                    self.hwnd,
                    TVM_GETITEMRECT,
                    Some(WPARAM(0)),
                    Some(LPARAM(&mut item_rc as *mut _ as isize)),
                )
                .0 != 0
            };
            let is_active = meta.is_some_and(|m| self.is_node_active(&m.kind));
            let is_pin = matches!(meta.map(|m| &m.kind), Some(TreeNodeKind::Pin { .. }));
            if have_rect && is_active {
                let accent = active_accent_rect(&item_rc);
                unsafe {
                    FillRect(cd.nmcd.hdc, &accent, theme.brush_focus_on_highlight);
                }
            }
            if have_rect && is_pin {
                let glyph = pin_glyph_rect(&item_rc);
                if glyph.right > glyph.left + 8 && glyph.left > item_rc.left + 24 {
                    let warm = theme.palette.warm_accent;
                    let (brush, glyph_color) = if is_active {
                        (theme.brush_sel, theme.palette.on_highlight(warm))
                    } else {
                        (theme.brush_tree, warm)
                    };
                    unsafe {
                        FillRect(cd.nmcd.hdc, &glyph, brush);
                        let old = SelectObject(cd.nmcd.hdc, HGDIOBJ(theme.font_icon.0));
                        SetTextColor(cd.nmcd.hdc, glyph_color);
                        SetBkMode(cd.nmcd.hdc, TRANSPARENT);
                        let mut buf = [0xE718u16];
                        let mut text_rc = glyph;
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
            let _ = (SetBkMode, TRANSPARENT);
            return CDRF_DODEFAULT as isize;
        }
        CDRF_DODEFAULT as isize
    }

    pub fn pin_path_at_point(&self, x: i32, y: i32) -> Option<WidePath> {
        let mut ht = TVHITTESTINFO {
            pt: POINT { x, y },
            ..Default::default()
        };
        unsafe {
            SendMessageW(
                self.hwnd,
                TVM_HITTEST,
                None,
                Some(LPARAM(&mut ht as *mut _ as isize)),
            );
        }
        if (ht.flags & TVHT_ONITEMBUTTON) != Default::default() || ht.hItem.0 == 0 {
            return None;
        }
        let meta = self.node_by_hitem(ht.hItem.0)?;
        let TreeNodeKind::Pin { path, .. } = &meta.kind else {
            return None;
        };
        let mut item_rc = RECT::default();
        let have_rect = unsafe {
            std::ptr::write_unaligned(&mut item_rc as *mut RECT as *mut isize, ht.hItem.0);
            SendMessageW(
                self.hwnd,
                TVM_GETITEMRECT,
                Some(WPARAM(0)),
                Some(LPARAM(&mut item_rc as *mut _ as isize)),
            )
            .0 != 0
        };
        if !have_rect {
            return None;
        }
        let glyph = pin_glyph_rect(&item_rc);
        if glyph.right > glyph.left + 8
            && glyph.left > item_rc.left + 24
            && x >= glyph.left
            && x < glyph.right
            && y >= glyph.top
            && y < glyph.bottom
        {
            Some(path.clone())
        } else {
            None
        }
    }

    fn is_node_active(&self, kind: &TreeNodeKind) -> bool {
        let Some(ref loc) = self.active_location else {
            return false;
        };
        match (kind, loc) {
            (TreeNodeKind::ThisPc, Location::ThisPc) => true,
            (TreeNodeKind::RecycleBin, Location::RecycleBin) => true,
            (
                TreeNodeKind::Pin { path, .. }
                | TreeNodeKind::Drive { path, .. }
                | TreeNodeKind::Folder { path },
                Location::FsPath(cur),
            ) => path == cur,
            _ => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_node_raw_with_icon(
        &mut self,
        parent: isize,
        after: isize,
        text: &str,
        cchildren: i32,
        expanded: bool,
        bold: bool,
        is_hidden: bool,
        icon_key: Option<String>,
        kind: TreeNodeKind,
    ) -> isize {
        let id = self.next_node_id;
        self.next_node_id += 1;
        let mut text_w: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        let mut state = 0u32;
        let mut state_mask = 0u32;
        if expanded {
            state |= TVIS_STATE_MASK_EXPANDED;
            state_mask |= TVIS_STATE_MASK_EXPANDED;
        }
        if bold {
            state |= TVIS_BOLD.0;
            state_mask |= TVIS_BOLD.0;
        }
        if is_hidden {
            state |= TVIS_CUT.0;
            state_mask |= TVIS_CUT.0;
        }

        let icon_idx = match kind {
            TreeNodeKind::PinnedHeader | TreeNodeKind::More { .. } => self.blank_icon_idx,
            _ => icon_key
                .as_deref()
                .and_then(|k| self.icon_indices.get(k).copied())
                .unwrap_or(self.folder_icon_idx),
        };

        let item = TVINSERTSTRUCTW {
            hParent: HTREEITEM(parent),
            hInsertAfter: HTREEITEM(after),
            Anonymous: windows::Win32::UI::Controls::TVINSERTSTRUCTW_0 {
                itemex: TVITEMEXW {
                    mask: TVIF_TEXT
                        | TVIF_CHILDREN
                        | TVIF_PARAM
                        | TVIF_STATE
                        | TVIF_IMAGE
                        | TVIF_SELECTEDIMAGE,
                    pszText: PWSTR(text_w.as_mut_ptr()),
                    cChildren: windows::Win32::UI::Controls::TVITEMEXW_CHILDREN(cchildren),
                    lParam: LPARAM(id as isize),
                    state,
                    stateMask: state_mask,
                    iImage: icon_idx,
                    iSelectedImage: icon_idx,
                    ..Default::default()
                },
            },
        };
        let hitem = unsafe {
            SendMessageW(
                self.hwnd,
                TVM_INSERTITEMW,
                None,
                Some(LPARAM(&item as *const _ as isize)),
            )
            .0
        };
        if hitem != 0 {
            self.hitem_to_id.insert(hitem, id);
            self.nodes.insert(
                id,
                TreeNodeMeta {
                    hitem,
                    kind,
                    children_loaded: false,
                    is_hidden,
                    icon_key,
                },
            );
        }
        hitem
    }

    fn set_cchildren(&self, hitem: isize, cchildren: i32) {
        let item = TVITEMW {
            mask: TVIF_CHILDREN,
            hItem: HTREEITEM(hitem),
            cChildren: windows::Win32::UI::Controls::TVITEMEXW_CHILDREN(cchildren),
            ..Default::default()
        };
        unsafe {
            SendMessageW(
                self.hwnd,
                TVM_SETITEMW,
                None,
                Some(LPARAM(&item as *const _ as isize)),
            );
        }
    }

    fn delete_children_of(&mut self, parent: isize) {
        // Collect and remove metadata records BEFORE TVE_COLLAPSERESET deletes the Win32 child
        // HTREEITEMs; otherwise collect_child_hitems would return empty and leak every subtree.
        let child_hitems = self.collect_child_hitems(parent);
        for c in child_hitems {
            self.remove_subtree_records(c);
        }
        unsafe {
            SendMessageW(
                self.hwnd,
                TVM_EXPAND,
                Some(WPARAM((TVE_COLLAPSE.0 | TVE_COLLAPSERESET.0) as usize)),
                Some(LPARAM(parent)),
            );
        }
    }

    fn remove_more_child(&mut self, parent: isize) {
        let children = self.collect_child_hitems(parent);
        for ch in children {
            if let Some(id) = self.hitem_to_id.get(&ch).copied()
                && matches!(
                    self.nodes.get(&id).map(|m| &m.kind),
                    Some(TreeNodeKind::More { .. })
                )
            {
                self.hitem_to_id.remove(&ch);
                self.nodes.remove(&id);
                unsafe {
                    SendMessageW(self.hwnd, TVM_DELETEITEM, None, Some(LPARAM(ch)));
                }
            }
        }
    }

    fn collect_child_hitems(&self, parent: isize) -> Vec<isize> {
        let mut out = Vec::new();
        let mut cur = unsafe {
            SendMessageW(
                self.hwnd,
                TVM_GETNEXTITEM,
                Some(WPARAM(TVGN_CHILD as usize)),
                Some(LPARAM(parent)),
            )
            .0
        };
        while cur != 0 {
            out.push(cur);
            cur = unsafe {
                SendMessageW(
                    self.hwnd,
                    TVM_GETNEXTITEM,
                    Some(WPARAM(TVGN_NEXT as usize)),
                    Some(LPARAM(cur)),
                )
                .0
            };
        }
        out
    }

    fn remove_subtree_records(&mut self, root: isize) {
        let children = self.collect_child_hitems(root);
        for ch in children {
            self.remove_subtree_records(ch);
        }
        if let Some(id) = self.hitem_to_id.remove(&root) {
            self.nodes.remove(&id);
        }
    }
}

fn set_tree_item_image(hwnd: HWND, hitem: isize, icon_idx: i32) {
    let item = TVITEMW {
        mask: TVIF_IMAGE | TVIF_SELECTEDIMAGE,
        hItem: HTREEITEM(hitem),
        iImage: icon_idx,
        iSelectedImage: icon_idx,
        ..Default::default()
    };
    unsafe {
        SendMessageW(
            hwnd,
            TVM_SETITEMW,
            None,
            Some(LPARAM(&item as *const _ as isize)),
        );
    }
}

fn add_transparent_icon(il: HIMAGELIST, icon_size: i32) -> i32 {
    if il.is_invalid() || icon_size <= 0 {
        return -1;
    }
    let screen_dc = unsafe { GetDC(None) };
    let mask_dc = unsafe { CreateCompatibleDC(Some(screen_dc)) };
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: icon_size,
            biHeight: -icon_size,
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
    let hbm_mask = unsafe { CreateBitmap(icon_size, icon_size, 1, 1, None) };
    let mut idx = -1;
    if let Ok(color_bmp) = hbm_color
        && !color_bmp.is_invalid()
        && !hbm_mask.is_invalid()
    {
        if !bits.is_null() {
            unsafe {
                std::ptr::write_bytes(bits as *mut u8, 0, (icon_size * icon_size * 4) as usize);
            }
        }
        let old_mask = unsafe { SelectObject(mask_dc, hbm_mask.into()) };
        unsafe {
            let _ = PatBlt(mask_dc, 0, 0, icon_size, icon_size, WHITENESS);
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
        let _ = DeleteDC(mask_dc);
        ReleaseDC(None, screen_dc);
    }
    idx
}

fn active_accent_rect(item: &RECT) -> RECT {
    let row_h = (item.bottom - item.top).max(16);
    let bar_w = if row_h >= 40 { 4 } else { 3 };
    let v_inset = (row_h / 5).clamp(4, 10);
    RECT {
        left: item.left,
        top: item.top + v_inset,
        right: (item.left + bar_w).min(item.right),
        bottom: (item.bottom - v_inset).max(item.top + v_inset + 2),
    }
}

fn pin_glyph_rect(item: &RECT) -> RECT {
    let row_h = (item.bottom - item.top).max(16);
    let size = (row_h - 6).clamp(14, 28);
    let right = item.right - 8;
    let left = right - size;
    let top = item.top + (row_h - size) / 2;
    RECT {
        left,
        top,
        right,
        bottom: top + size,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_glyph_rect_centers_at_standard_and_high_dpi() {
        let rc_100 = RECT {
            left: 0,
            top: 0,
            right: 212,
            bottom: 30,
        };
        let g1 = pin_glyph_rect(&rc_100);
        assert_eq!(g1.right, 204);
        assert_eq!(g1.bottom - g1.top, 24);
        assert_eq!(g1.top, 3);

        let rc_200 = RECT {
            left: 0,
            top: 100,
            right: 424,
            bottom: 160,
        };
        let g2 = pin_glyph_rect(&rc_200);
        assert_eq!(g2.right, 416);
        assert_eq!(g2.bottom - g2.top, 28);
        assert_eq!(g2.top, 116);
    }

    #[test]
    fn tree_path_icon_key_strips_extended_prefix_and_lowercases() {
        let k1 = tree_path_icon_key(&WidePath::from_str_lossless(r"\\?\C:\Users\Test\Downloads"));
        let k2 = tree_path_icon_key(&WidePath::from_str_lossless(r"c:\users\test\downloads"));
        assert_eq!(k1, "tree:c:\\users\\test\\downloads");
        assert_eq!(k1, k2);
    }

    #[test]
    fn active_accent_rect_stays_flush_left_and_clears_chevron() {
        let rc_100 = RECT {
            left: 0,
            top: 0,
            right: 212,
            bottom: 30,
        };
        let a1 = active_accent_rect(&rc_100);
        assert_eq!(a1.left, 0);
        assert_eq!(a1.right, 3);
        assert_eq!(a1.top, 6);
        assert_eq!(a1.bottom, 24);

        let rc_200 = RECT {
            left: 0,
            top: 100,
            right: 424,
            bottom: 160,
        };
        let a2 = active_accent_rect(&rc_200);
        assert_eq!(a2.left, 0);
        assert_eq!(a2.right, 4);
        assert_eq!(a2.top, 110);
        assert_eq!(a2.bottom, 150);
    }

    #[test]
    fn compute_pin_reorder_handles_moves_and_noops() {
        assert_eq!(compute_pin_reorder(0, 0, 0), None);
        assert_eq!(compute_pin_reorder(1, 0, 0), None);
        assert_eq!(compute_pin_reorder(3, 1, 1), None);
        assert_eq!(compute_pin_reorder(3, 1, 2), None);
        assert_eq!(compute_pin_reorder(3, 3, 0), None);
        assert_eq!(compute_pin_reorder(3, 0, 4), None);

        // Move first pin to end (slot 3 -> insert index 2 after removing 0)
        assert_eq!(compute_pin_reorder(3, 0, 3), Some(2));
        // Move last pin to top (slot 0 -> insert index 0)
        assert_eq!(compute_pin_reorder(3, 2, 0), Some(0));
        // Move middle pin to top
        assert_eq!(compute_pin_reorder(3, 1, 0), Some(0));
        // Move top pin between index 1 and 2
        assert_eq!(compute_pin_reorder(3, 0, 2), Some(1));
    }

    #[test]
    fn apply_pin_folder_drop_inserts_deduplicates_and_moves_existing_pins() {
        let mut pins = vec![
            PinEntry {
                label: "My Docs".to_string(),
                path: r"C:\Users\Test\Documents".to_string(),
            },
            PinEntry {
                label: "Downloads".to_string(),
                path: r"C:\Users\Test\Downloads".to_string(),
            },
        ];

        // Drop a new folder at slot 1
        let changed = apply_pin_folder_drop(
            &mut pins,
            &[WidePath::from_str_lossless(r"C:\Projects")],
            Some(1),
        );
        assert!(changed);
        assert_eq!(pins.len(), 3);
        assert_eq!(pins[1].path, r"C:\Projects");
        assert_eq!(pins[1].label, "Projects");

        // Drop an existing folder (different case) at end -> moves and preserves custom label
        let moved = apply_pin_folder_drop(
            &mut pins,
            &[WidePath::from_str_lossless(r"c:\users\test\documents")],
            Some(3),
        );
        assert!(moved);
        assert_eq!(pins.len(), 3);
        assert_eq!(pins[2].path, r"C:\Users\Test\Documents");
        assert_eq!(pins[2].label, "My Docs");

        // Dropping the same folder in its current slot is a no-op
        let noop = apply_pin_folder_drop(
            &mut pins,
            &[WidePath::from_str_lossless(r"C:\Users\Test\Documents")],
            Some(2),
        );
        assert!(!noop);
        assert_eq!(pins.len(), 3);
    }
}
