use crate::fs::drives::DriveInfo;
use crate::fs::tree_loader::{TREE_MAX_MATERIALIZED_NODES, TreeChildrenResult};
use crate::jobs::JobRuntime;
use crate::model::location::{Location, WidePath};
use crate::settings::PinEntry;
use crate::ui::theme::ThemeResources;
use std::collections::HashMap;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    DT_CENTER, DT_SINGLELINE, DT_VCENTER, DrawTextW, FillRect, HGDIOBJ, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::Controls::{
    CDDS_ITEMPOSTPAINT, CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDRF_DODEFAULT, CDRF_NEWFONT,
    CDRF_NOTIFYITEMDRAW, CDRF_NOTIFYPOSTPAINT, HTREEITEM, NMTREEVIEWW, NMTVCUSTOMDRAW, TV_FIRST,
    TVE_COLLAPSE, TVE_COLLAPSERESET, TVE_EXPAND, TVGN_CHILD, TVGN_NEXT, TVHITTESTINFO,
    TVHT_ONITEMBUTTON, TVI_LAST, TVI_ROOT, TVIF_CHILDREN, TVIF_PARAM, TVIF_STATE, TVIF_TEXT,
    TVINSERTSTRUCTW, TVIS_BOLD, TVIS_EXPANDED, TVITEMEXW, TVITEMW, TVM_DELETEITEM, TVM_EXPAND,
    TVM_GETITEMRECT, TVM_GETNEXTITEM, TVM_HITTEST, TVM_INSERTITEMW, TVM_SETBKCOLOR,
    TVM_SETEXTENDEDSTYLE, TVM_SETITEMHEIGHT, TVM_SETITEMW, TVM_SETTEXTCOLOR, TVS_EX_DOUBLEBUFFER,
    TVS_FULLROWSELECT, TVS_HASBUTTONS, TVS_LINESATROOT, TVS_NOHSCROLL, TVS_SHOWSELALWAYS,
    WC_TREEVIEWW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, HMENU, SendMessageW, WM_SETFONT, WS_CHILD, WS_CLIPSIBLINGS, WS_TABSTOP,
};
use windows::core::{PCWSTR, PWSTR};

pub const IDC_TREEVIEW: usize = 1002;
const TVIS_STATE_MASK_EXPANDED: u32 = TVIS_EXPANDED.0;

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
}

pub struct TreeViewController {
    pub hwnd: HWND,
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
}

impl TreeViewController {
    pub fn create(parent: HWND, hinst: HINSTANCE, row_h: i32) -> Self {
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
        };
        ctrl.init_roots();
        ctrl
    }

    fn init_roots(&mut self) {
        let hdr = self.insert_node(
            TVI_ROOT.0,
            "Pinned",
            0,
            false,
            true,
            TreeNodeKind::PinnedHeader,
        );
        self.pinned_header_hitem = hdr;

        let (pc_id, pc_h) =
            self.insert_node_with_id(TVI_ROOT.0, "This PC", 1, true, false, TreeNodeKind::ThisPc);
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
        self.insert_node(
            TVI_ROOT.0,
            "Recycle Bin",
            0,
            false,
            false,
            TreeNodeKind::RecycleBin,
        );
    }

    pub fn apply_theme(&self, theme: &ThemeResources, row_h: i32) {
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
            let h = self.insert_node_after(
                TVI_ROOT.0,
                insert_after,
                &pin.label,
                0,
                false,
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
            let h = self.insert_node(
                self.this_pc_hitem,
                &d.tree_label(),
                1,
                false,
                false,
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
                    jobs.spawn_tree_children(node_id, path, 0);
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
                let cchildren = if child.is_reparse_point { 0 } else { 1 };
                self.insert_node(
                    parent_meta.hitem,
                    &child.name,
                    cchildren,
                    false,
                    false,
                    TreeNodeKind::Folder { path: child.path },
                );
            }
            if res.has_more && self.nodes.len() < TREE_MAX_MATERIALIZED_NODES {
                self.insert_node(
                    parent_meta.hitem,
                    "More…",
                    0,
                    false,
                    false,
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

            if is_header {
                cd.clrText = theme.palette.secondary;
                cd.clrTextBk = theme.palette.tree_bg;
                return (CDRF_NEWFONT | CDRF_NOTIFYPOSTPAINT) as isize;
            }
            if is_active {
                cd.clrText = theme.palette.text;
                cd.clrTextBk = theme.palette.selection;
            } else {
                cd.clrText = theme.palette.text;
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
                let accent = RECT {
                    left: item_rc.left + 4,
                    top: item_rc.top + 3,
                    right: item_rc.left + 7,
                    bottom: item_rc.bottom - 3,
                };
                unsafe {
                    FillRect(cd.nmcd.hdc, &accent, theme.brush_focus);
                }
            }
            if have_rect && is_pin {
                let glyph = pin_glyph_rect(&item_rc);
                if glyph.right > glyph.left + 8 && glyph.left > item_rc.left + 24 {
                    let brush = if is_active {
                        theme.brush_sel
                    } else {
                        theme.brush_tree
                    };
                    unsafe {
                        FillRect(cd.nmcd.hdc, &glyph, brush);
                        let old = SelectObject(cd.nmcd.hdc, HGDIOBJ(theme.font_icon.0));
                        SetTextColor(cd.nmcd.hdc, theme.palette.warm_accent);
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

    fn insert_node(
        &mut self,
        parent: isize,
        text: &str,
        cchildren: i32,
        expanded: bool,
        bold: bool,
        kind: TreeNodeKind,
    ) -> isize {
        self.insert_node_with_id(parent, text, cchildren, expanded, bold, kind)
            .1
    }

    fn insert_node_with_id(
        &mut self,
        parent: isize,
        text: &str,
        cchildren: i32,
        expanded: bool,
        bold: bool,
        kind: TreeNodeKind,
    ) -> (u64, isize) {
        let h =
            self.insert_node_after_raw(parent, TVI_LAST.0, text, cchildren, expanded, bold, kind);
        let id = *self.hitem_to_id.get(&h).unwrap_or(&0);
        (id, h)
    }

    fn insert_node_after(
        &mut self,
        parent: isize,
        after: isize,
        text: &str,
        cchildren: i32,
        bold: bool,
        kind: TreeNodeKind,
    ) -> isize {
        self.insert_node_after_raw(parent, after, text, cchildren, false, bold, kind)
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_node_after_raw(
        &mut self,
        parent: isize,
        after: isize,
        text: &str,
        cchildren: i32,
        expanded: bool,
        bold: bool,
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

        let item = TVINSERTSTRUCTW {
            hParent: HTREEITEM(parent),
            hInsertAfter: HTREEITEM(after),
            Anonymous: windows::Win32::UI::Controls::TVINSERTSTRUCTW_0 {
                itemex: TVITEMEXW {
                    mask: TVIF_TEXT | TVIF_CHILDREN | TVIF_PARAM | TVIF_STATE,
                    pszText: PWSTR(text_w.as_mut_ptr()),
                    cChildren: windows::Win32::UI::Controls::TVITEMEXW_CHILDREN(cchildren),
                    lParam: LPARAM(id as isize),
                    state,
                    stateMask: state_mask,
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
        unsafe {
            SendMessageW(
                self.hwnd,
                TVM_EXPAND,
                Some(WPARAM((TVE_COLLAPSE.0 | TVE_COLLAPSERESET.0) as usize)),
                Some(LPARAM(parent)),
            );
        }
        // Clean metadata entries whose hitems are no longer in tree
        let child_hitems = self.collect_child_hitems(parent);
        for c in child_hitems {
            self.remove_subtree_records(c);
            unsafe {
                SendMessageW(self.hwnd, TVM_DELETEITEM, None, Some(LPARAM(c)));
            }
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
}
