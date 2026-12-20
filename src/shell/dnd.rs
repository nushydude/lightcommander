use crate::model::location::WidePath;
use crate::shell::clipboard::validate_transfer_targets;
use crate::shell::file_ops::{create_shortcut_lnk, strip_extended_prefix_string};
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, HWND, LPARAM, POINT, POINTL,
    RECT, S_OK, WPARAM,
};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::Storage::FileSystem::GetVolumePathNameW;
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE, DoDragDrop,
    IDropSource, IDropSource_Impl, IDropTarget, IDropTarget_Impl, ReleaseStgMedium,
};
use windows::Win32::System::SystemServices::{
    MK_CONTROL, MK_LBUTTON, MK_RBUTTON, MK_SHIFT, MODIFIERKEYS_FLAGS,
};
use windows::Win32::UI::Controls::{
    LIST_VIEW_ITEM_STATE_FLAGS, LVHITTESTINFO, LVIS_DROPHILITED, LVITEMW, LVM_GETHEADER,
    LVM_HITTEST, LVM_SCROLL, LVM_SETITEMSTATE,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, DragQueryFileW, HDROP, ILFree, SHCreateShellItemArrayFromIDLists,
    SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetWindowRect, SendMessageW};
use windows::core::{BOOL, HRESULT, PCWSTR, Result, implement};

const CF_HDROP_U16: u16 = 15;
const MK_ALT: u32 = 0x0020;
const EDGE_SCROLL_ZONE_PX: i32 = 28;
const EDGE_SCROLL_STEP_PX: isize = 24;
const EDGE_SCROLL_INTERVAL: Duration = Duration::from_millis(80);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropAction {
    Copy,
    Move,
    Link,
}

impl DropAction {
    pub fn to_dropeffect(self) -> DROPEFFECT {
        match self {
            DropAction::Copy => DROPEFFECT_COPY,
            DropAction::Move => DROPEFFECT_MOVE,
            DropAction::Link => DROPEFFECT_LINK,
        }
    }
}

#[derive(Clone, Debug)]
pub struct DropPayload {
    pub sources: Vec<WidePath>,
    pub dest: WidePath,
    pub action: DropAction,
    pub is_right_drag: bool,
    pub screen_pt: POINT,
    pub data_object: Option<IDataObject>,
}

/// Returns `Some((dest_dir, is_row_target))`. `is_row_target` must be `true` ONLY when hovering
/// over an actual subfolder row (not a regular file falling back to the current directory).
pub type ResolveDropFolderFn = Box<dyn Fn(Option<usize>) -> Option<(WidePath, bool)>>;
pub type SimpleResolveDestFn = Box<dyn Fn(POINT) -> Option<WidePath>>;
pub type SimpleHoverFn = Box<dyn Fn(Option<POINT>)>;
pub type DropEligibilityFn = Box<dyn Fn() -> bool>;
pub type GatedDropDispatchFn = Box<dyn Fn(DropPayload) -> bool>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeDropTargetKind {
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

#[derive(Clone, Debug)]
pub enum TreeDropOutcome {
    PinFolders { sources: Vec<WidePath>, slot: usize },
    Transfer(DropPayload),
}

pub type TreeResolveTargetFn = Box<dyn Fn(POINT, &[WidePath]) -> Option<TreeDropTargetKind>>;
pub type TreeHoverFn = Box<dyn Fn(Option<TreeDropTargetKind>)>;
pub type TreeDropDispatchFn = Box<dyn Fn(TreeDropOutcome) -> bool>;

/// Create `.lnk` shortcuts for dropped items inside `dest_dir`.
pub fn execute_link_drop(
    sources: &[WidePath],
    dest_dir: &WidePath,
) -> std::result::Result<Vec<WidePath>, String> {
    if sources.is_empty() {
        return Err("No items to link.".to_string());
    }
    let mut created = Vec::with_capacity(sources.len());
    for src in sources {
        created.push(create_shortcut_lnk(src, dest_dir)?);
    }
    Ok(created)
}

fn resolve_drop_action(
    sources: &[WidePath],
    dest_path: &WidePath,
    grfkeystate: MODIFIERKEYS_FLAGS,
    allowed: DROPEFFECT,
) -> Option<DropAction> {
    let want_alt = (grfkeystate.0 & MK_ALT) != 0;
    let want_copy = (grfkeystate.0 & MK_CONTROL.0) != 0;
    let want_move = (grfkeystate.0 & MK_SHIFT.0) != 0;

    let preferred = if want_alt || (want_copy && want_move) {
        DropAction::Link
    } else if want_copy {
        DropAction::Copy
    } else if want_move || same_volume(&sources[0], dest_path) {
        DropAction::Move
    } else {
        DropAction::Copy
    };

    let candidates: [DropAction; 3] = match preferred {
        DropAction::Link => [DropAction::Link, DropAction::Copy, DropAction::Move],
        DropAction::Copy => [DropAction::Copy, DropAction::Move, DropAction::Link],
        DropAction::Move => [DropAction::Move, DropAction::Copy, DropAction::Link],
    };

    for cand in candidates {
        if (allowed.0 & cand.to_dropeffect().0) == 0 {
            continue;
        }
        let valid = match cand {
            DropAction::Link => !sources.is_empty(),
            DropAction::Copy => validate_transfer_targets(sources, dest_path, false).is_ok(),
            DropAction::Move => validate_transfer_targets(sources, dest_path, true).is_ok(),
        };
        if valid {
            return Some(cand);
        }
    }
    None
}

#[implement(IDropSource)]
pub struct LcDropSource;

impl IDropSource_Impl for LcDropSource_Impl {
    fn QueryContinueDrag(&self, fescapepressed: BOOL, grfkeystate: MODIFIERKEYS_FLAGS) -> HRESULT {
        if fescapepressed.as_bool() {
            return DRAGDROP_S_CANCEL;
        }
        if (grfkeystate.0 & (MK_LBUTTON.0 | MK_RBUTTON.0)) == 0 {
            return DRAGDROP_S_DROP;
        }
        S_OK
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

#[implement(IDropTarget)]
pub struct LcDropTarget {
    listview_hwnd: HWND,
    eligibility_fn: DropEligibilityFn,
    resolve_dest: ResolveDropFolderFn,
    on_drop: GatedDropDispatchFn,
    drag_sources: RefCell<Vec<WidePath>>,
    highlighted_row: RefCell<Option<usize>>,
    is_right_drag: Cell<bool>,
    last_auto_scroll: RefCell<Option<Instant>>,
}

impl LcDropTarget {
    pub fn new_gated(
        listview_hwnd: HWND,
        eligibility_fn: DropEligibilityFn,
        resolve_dest: ResolveDropFolderFn,
        on_drop: GatedDropDispatchFn,
    ) -> Self {
        Self {
            listview_hwnd,
            eligibility_fn,
            resolve_dest,
            on_drop,
            drag_sources: RefCell::new(Vec::new()),
            highlighted_row: RefCell::new(None),
            is_right_drag: Cell::new(false),
            last_auto_scroll: RefCell::new(None),
        }
    }

    fn clear_highlight(&self) {
        if let Some(prev) = self.highlighted_row.borrow_mut().take() {
            set_row_drop_hilite(self.listview_hwnd, prev, false);
        }
    }

    fn maybe_auto_scroll(&self, pt: &POINTL) {
        let now = Instant::now();
        if let Some(prev) = *self.last_auto_scroll.borrow()
            && now.duration_since(prev) < EDGE_SCROLL_INTERVAL
        {
            return;
        }
        let mut cpt = POINT { x: pt.x, y: pt.y };
        let mut client = RECT::default();
        unsafe {
            let _ = ScreenToClient(self.listview_hwnd, &mut cpt);
            if GetClientRect(self.listview_hwnd, &mut client).is_err() {
                return;
            }
        }
        let hdr_raw = unsafe { SendMessageW(self.listview_hwnd, LVM_GETHEADER, None, None).0 };
        let header_h = if hdr_raw != 0 {
            let mut hrc = RECT::default();
            if unsafe { GetWindowRect(HWND(hdr_raw as *mut _), &mut hrc) }.is_ok() {
                (hrc.bottom - hrc.top).max(0)
            } else {
                0
            }
        } else {
            0
        };
        let top_band_end = header_h + EDGE_SCROLL_ZONE_PX;
        let bottom_band_start = (client.bottom - EDGE_SCROLL_ZONE_PX).max(top_band_end);
        let dy = if cpt.y >= header_h && cpt.y < top_band_end {
            -EDGE_SCROLL_STEP_PX
        } else if cpt.y > bottom_band_start && cpt.y <= client.bottom {
            EDGE_SCROLL_STEP_PX
        } else {
            0
        };
        if dy != 0 {
            unsafe {
                let _ = SendMessageW(
                    self.listview_hwnd,
                    LVM_SCROLL,
                    Some(WPARAM(0)),
                    Some(LPARAM(dy)),
                );
            }
            *self.last_auto_scroll.borrow_mut() = Some(now);
        }
    }

    fn hit_test_row(&self, pt: &POINTL) -> Option<usize> {
        let mut cpt = POINT { x: pt.x, y: pt.y };
        unsafe {
            let _ = ScreenToClient(self.listview_hwnd, &mut cpt);
        }
        let mut ht = LVHITTESTINFO {
            pt: cpt,
            ..Default::default()
        };
        let row = unsafe {
            SendMessageW(
                self.listview_hwnd,
                LVM_HITTEST,
                None,
                Some(LPARAM(&mut ht as *mut _ as isize)),
            )
            .0
        };
        if row >= 0 { Some(row as usize) } else { None }
    }

    fn compute_effect(
        &self,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        allowed: DROPEFFECT,
    ) -> (Option<DropAction>, Option<WidePath>) {
        if !(self.eligibility_fn)() {
            self.clear_highlight();
            return (None, None);
        }
        let sources = self.drag_sources.borrow();
        if sources.is_empty() {
            return (None, None);
        }

        let row = self.hit_test_row(pt);
        let resolved = (self.resolve_dest)(row);
        if let (Some(r), Some((_, true))) = (row, resolved.as_ref()) {
            let cur_hilite = *self.highlighted_row.borrow();
            if cur_hilite != Some(r) {
                self.clear_highlight();
                set_row_drop_hilite(self.listview_hwnd, r, true);
                *self.highlighted_row.borrow_mut() = Some(r);
            }
        } else {
            self.clear_highlight();
        }

        let Some((dest_path, _)) = resolved else {
            return (None, None);
        };

        let action = resolve_drop_action(&sources, &dest_path, grfkeystate, allowed);
        if action.is_some() {
            (action, Some(dest_path))
        } else {
            (None, None)
        }
    }
}

impl IDropTarget_Impl for LcDropTarget_Impl {
    fn DragEnter(
        &self,
        pdataobj: windows::core::Ref<'_, IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        self.is_right_drag.set((grfkeystate.0 & MK_RBUTTON.0) != 0);
        *self.last_auto_scroll.borrow_mut() = None;
        let paths = pdataobj
            .as_ref()
            .map(extract_hdrop_paths)
            .unwrap_or_default();
        *self.drag_sources.borrow_mut() = paths;
        let allowed = unsafe { *pdweffect };
        let (action, _) = self.compute_effect(grfkeystate, pt, allowed);
        unsafe {
            *pdweffect = action.map_or(DROPEFFECT_NONE, DropAction::to_dropeffect);
        }
        Ok(())
    }

    fn DragOver(
        &self,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        if (grfkeystate.0 & MK_RBUTTON.0) != 0 {
            self.is_right_drag.set(true);
        }
        self.maybe_auto_scroll(pt);
        let allowed = unsafe { *pdweffect };
        let (action, _) = self.compute_effect(grfkeystate, pt, allowed);
        unsafe {
            *pdweffect = action.map_or(DROPEFFECT_NONE, DropAction::to_dropeffect);
        }
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        self.clear_highlight();
        self.is_right_drag.set(false);
        *self.last_auto_scroll.borrow_mut() = None;
        self.drag_sources.borrow_mut().clear();
        Ok(())
    }

    fn Drop(
        &self,
        pdataobj: windows::core::Ref<'_, IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        self.clear_highlight();
        let right_drag = self.is_right_drag.replace(false);
        *self.last_auto_scroll.borrow_mut() = None;
        let paths = pdataobj
            .as_ref()
            .map(extract_hdrop_paths)
            .unwrap_or_default();
        *self.drag_sources.borrow_mut() = paths;
        let allowed = unsafe { *pdweffect };
        let (action_opt, dest) = self.compute_effect(grfkeystate, pt, allowed);
        let sources = std::mem::take(&mut *self.drag_sources.borrow_mut());
        let mut final_eff = action_opt.map_or(DROPEFFECT_NONE, DropAction::to_dropeffect);
        if let (Some(action), Some(dest_dir)) = (action_opt, dest) {
            let data_obj = pdataobj.as_ref().cloned();
            let dispatched = (self.on_drop)(DropPayload {
                sources,
                dest: dest_dir,
                action,
                is_right_drag: right_drag,
                screen_pt: POINT { x: pt.x, y: pt.y },
                data_object: data_obj,
            });
            if !dispatched || right_drag || action == DropAction::Move {
                final_eff = DROPEFFECT_NONE;
            }
        }
        unsafe {
            *pdweffect = final_eff;
        }
        Ok(())
    }
}

/// Reusable `IDropTarget` for tab/breadcrumb chrome and This PC drive tiles.
#[implement(IDropTarget)]
pub struct SimpleDropTarget {
    eligibility_fn: DropEligibilityFn,
    resolve_dest: SimpleResolveDestFn,
    on_hover: SimpleHoverFn,
    on_drop: GatedDropDispatchFn,
    drag_sources: RefCell<Vec<WidePath>>,
    is_right_drag: Cell<bool>,
}

impl SimpleDropTarget {
    pub fn new(
        eligibility_fn: DropEligibilityFn,
        resolve_dest: SimpleResolveDestFn,
        on_hover: SimpleHoverFn,
        on_drop: GatedDropDispatchFn,
    ) -> Self {
        Self {
            eligibility_fn,
            resolve_dest,
            on_hover,
            on_drop,
            drag_sources: RefCell::new(Vec::new()),
            is_right_drag: Cell::new(false),
        }
    }

    fn compute_effect(
        &self,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        allowed: DROPEFFECT,
        notify_hover: bool,
    ) -> (Option<DropAction>, Option<WidePath>) {
        if !(self.eligibility_fn)() {
            if notify_hover {
                (self.on_hover)(None);
            }
            return (None, None);
        }
        let sources = self.drag_sources.borrow();
        if sources.is_empty() {
            if notify_hover {
                (self.on_hover)(None);
            }
            return (None, None);
        }
        let screen_pt = POINT { x: pt.x, y: pt.y };
        if notify_hover {
            (self.on_hover)(Some(screen_pt));
        }
        let Some(dest_path) = (self.resolve_dest)(screen_pt) else {
            return (None, None);
        };
        let action = resolve_drop_action(&sources, &dest_path, grfkeystate, allowed);
        if action.is_some() {
            (action, Some(dest_path))
        } else {
            (None, None)
        }
    }
}

impl IDropTarget_Impl for SimpleDropTarget_Impl {
    fn DragEnter(
        &self,
        pdataobj: windows::core::Ref<'_, IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        self.is_right_drag.set((grfkeystate.0 & MK_RBUTTON.0) != 0);
        let paths = pdataobj
            .as_ref()
            .map(extract_hdrop_paths)
            .unwrap_or_default();
        *self.drag_sources.borrow_mut() = paths;
        let allowed = unsafe { *pdweffect };
        let (action, _) = self.compute_effect(grfkeystate, pt, allowed, true);
        unsafe {
            *pdweffect = action.map_or(DROPEFFECT_NONE, DropAction::to_dropeffect);
        }
        Ok(())
    }

    fn DragOver(
        &self,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        if (grfkeystate.0 & MK_RBUTTON.0) != 0 {
            self.is_right_drag.set(true);
        }
        let allowed = unsafe { *pdweffect };
        let (action, _) = self.compute_effect(grfkeystate, pt, allowed, true);
        unsafe {
            *pdweffect = action.map_or(DROPEFFECT_NONE, DropAction::to_dropeffect);
        }
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        (self.on_hover)(None);
        self.is_right_drag.set(false);
        self.drag_sources.borrow_mut().clear();
        Ok(())
    }

    fn Drop(
        &self,
        pdataobj: windows::core::Ref<'_, IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        (self.on_hover)(None);
        let right_drag = self.is_right_drag.replace(false);
        let paths = pdataobj
            .as_ref()
            .map(extract_hdrop_paths)
            .unwrap_or_default();
        *self.drag_sources.borrow_mut() = paths;
        let allowed = unsafe { *pdweffect };
        let (action_opt, dest) = self.compute_effect(grfkeystate, pt, allowed, false);
        let sources = std::mem::take(&mut *self.drag_sources.borrow_mut());
        let mut final_eff = action_opt.map_or(DROPEFFECT_NONE, DropAction::to_dropeffect);
        if let (Some(action), Some(dest_dir)) = (action_opt, dest) {
            let data_obj = pdataobj.as_ref().cloned();
            let dispatched = (self.on_drop)(DropPayload {
                sources,
                dest: dest_dir,
                action,
                is_right_drag: right_drag,
                screen_pt: POINT { x: pt.x, y: pt.y },
                data_object: data_obj,
            });
            if !dispatched || right_drag || action == DropAction::Move {
                final_eff = DROPEFFECT_NONE;
            }
        }
        unsafe {
            *pdweffect = final_eff;
        }
        Ok(())
    }
}

/// TreeView-specific `IDropTarget` that supports both pinning/reordering folders in the Pinned
/// section (`DROPEFFECT_LINK` + insert mark) and transferring files into pinned/drive/folder rows
/// (`Copy`/`Move`/`Link` + `TVGN_DROPHILITE`).
#[implement(IDropTarget)]
pub struct TreeDropTarget {
    eligibility_fn: DropEligibilityFn,
    resolve_target: TreeResolveTargetFn,
    on_hover: TreeHoverFn,
    on_drop: TreeDropDispatchFn,
    drag_sources: RefCell<Vec<WidePath>>,
    is_right_drag: Cell<bool>,
}

impl TreeDropTarget {
    pub fn new(
        eligibility_fn: DropEligibilityFn,
        resolve_target: TreeResolveTargetFn,
        on_hover: TreeHoverFn,
        on_drop: TreeDropDispatchFn,
    ) -> Self {
        Self {
            eligibility_fn,
            resolve_target,
            on_hover,
            on_drop,
            drag_sources: RefCell::new(Vec::new()),
            is_right_drag: Cell::new(false),
        }
    }

    fn compute_target(
        &self,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        allowed: DROPEFFECT,
        notify_hover: bool,
    ) -> (DROPEFFECT, Option<(TreeDropTargetKind, Option<DropAction>)>) {
        if !(self.eligibility_fn)() {
            if notify_hover {
                (self.on_hover)(None);
            }
            return (DROPEFFECT_NONE, None);
        }
        let sources = self.drag_sources.borrow();
        if sources.is_empty() {
            if notify_hover {
                (self.on_hover)(None);
            }
            return (DROPEFFECT_NONE, None);
        }
        let screen_pt = POINT { x: pt.x, y: pt.y };
        let Some(target) = (self.resolve_target)(screen_pt, &sources) else {
            if notify_hover {
                (self.on_hover)(None);
            }
            return (DROPEFFECT_NONE, None);
        };
        match &target {
            TreeDropTargetKind::PinSlot { .. } => {
                let eff = if (allowed & DROPEFFECT_LINK) != DROPEFFECT_NONE {
                    DROPEFFECT_LINK
                } else if (allowed & DROPEFFECT_COPY) != DROPEFFECT_NONE {
                    DROPEFFECT_COPY
                } else if (allowed & DROPEFFECT_MOVE) != DROPEFFECT_NONE {
                    DROPEFFECT_MOVE
                } else {
                    DROPEFFECT_NONE
                };
                if eff == DROPEFFECT_NONE {
                    if notify_hover {
                        (self.on_hover)(None);
                    }
                    return (DROPEFFECT_NONE, None);
                }
                if notify_hover {
                    (self.on_hover)(Some(target.clone()));
                }
                (eff, Some((target, None)))
            }
            TreeDropTargetKind::FolderRow { path, .. } => {
                let Some(action) = resolve_drop_action(&sources, path, grfkeystate, allowed) else {
                    if notify_hover {
                        (self.on_hover)(None);
                    }
                    return (DROPEFFECT_NONE, None);
                };
                if notify_hover {
                    (self.on_hover)(Some(target.clone()));
                }
                (action.to_dropeffect(), Some((target, Some(action))))
            }
        }
    }
}

impl IDropTarget_Impl for TreeDropTarget_Impl {
    fn DragEnter(
        &self,
        pdataobj: windows::core::Ref<'_, IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        self.is_right_drag.set((grfkeystate.0 & MK_RBUTTON.0) != 0);
        let paths = pdataobj
            .as_ref()
            .map(extract_hdrop_paths)
            .unwrap_or_default();
        *self.drag_sources.borrow_mut() = paths;
        let allowed = unsafe { *pdweffect };
        let (eff, _) = self.compute_target(grfkeystate, pt, allowed, true);
        unsafe {
            *pdweffect = eff;
        }
        Ok(())
    }

    fn DragOver(
        &self,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        if (grfkeystate.0 & MK_RBUTTON.0) != 0 {
            self.is_right_drag.set(true);
        }
        let allowed = unsafe { *pdweffect };
        let (eff, _) = self.compute_target(grfkeystate, pt, allowed, true);
        unsafe {
            *pdweffect = eff;
        }
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        (self.on_hover)(None);
        self.is_right_drag.set(false);
        self.drag_sources.borrow_mut().clear();
        Ok(())
    }

    fn Drop(
        &self,
        pdataobj: windows::core::Ref<'_, IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> Result<()> {
        (self.on_hover)(None);
        let right_drag = self.is_right_drag.replace(false);
        let paths = pdataobj
            .as_ref()
            .map(extract_hdrop_paths)
            .unwrap_or_default();
        *self.drag_sources.borrow_mut() = paths;
        let allowed = unsafe { *pdweffect };
        let (mut final_eff, resolved) = self.compute_target(grfkeystate, pt, allowed, false);
        let sources = std::mem::take(&mut *self.drag_sources.borrow_mut());
        if let Some((target, action_opt)) = resolved {
            match target {
                TreeDropTargetKind::PinSlot { slot, .. } => {
                    let dispatched = (self.on_drop)(TreeDropOutcome::PinFolders { sources, slot });
                    // Always report DROPEFFECT_NONE/LINK without Move so the drag source never
                    // deletes the pinned folder.
                    final_eff = if dispatched && (allowed & DROPEFFECT_LINK) != DROPEFFECT_NONE {
                        DROPEFFECT_LINK
                    } else {
                        DROPEFFECT_NONE
                    };
                }
                TreeDropTargetKind::FolderRow { path, .. } => {
                    if let Some(action) = action_opt {
                        let data_obj = pdataobj.as_ref().cloned();
                        let dispatched = (self.on_drop)(TreeDropOutcome::Transfer(DropPayload {
                            sources,
                            dest: path,
                            action,
                            is_right_drag: right_drag,
                            screen_pt: POINT { x: pt.x, y: pt.y },
                            data_object: data_obj,
                        }));
                        if !dispatched || right_drag || action == DropAction::Move {
                            final_eff = DROPEFFECT_NONE;
                        }
                    } else {
                        final_eff = DROPEFFECT_NONE;
                    }
                }
            }
        }
        unsafe {
            *pdweffect = final_eff;
        }
        Ok(())
    }
}

fn extract_hdrop_paths(data_obj: &IDataObject) -> Vec<WidePath> {
    let fe = FORMATETC {
        cfFormat: CF_HDROP_U16,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let mut med = match unsafe { data_obj.GetData(&fe) } {
        Ok(m) => m,
        Err(_) => return Vec::new(),
    };
    let mut paths = Vec::new();
    unsafe {
        if med.tymed == TYMED_HGLOBAL.0 as u32 && !med.u.hGlobal.0.is_null() {
            let hdrop = HDROP(med.u.hGlobal.0);
            let count = DragQueryFileW(hdrop, u32::MAX, None);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None);
                if len > 0 {
                    let mut buf = vec![0u16; len as usize + 1];
                    let got = DragQueryFileW(hdrop, i, Some(&mut buf));
                    if got > 0 {
                        paths.push(WidePath::from_slice(&buf[..got as usize]));
                    }
                }
            }
        }
        ReleaseStgMedium(&mut med);
    }
    paths
}

fn set_row_drop_hilite(lv: HWND, row: usize, on: bool) {
    let item = LVITEMW {
        stateMask: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_DROPHILITED.0),
        state: LIST_VIEW_ITEM_STATE_FLAGS(if on { LVIS_DROPHILITED.0 } else { 0 }),
        ..Default::default()
    };
    unsafe {
        SendMessageW(
            lv,
            LVM_SETITEMSTATE,
            Some(windows::Win32::Foundation::WPARAM(row)),
            Some(LPARAM(&item as *const _ as isize)),
        );
    }
}

pub fn same_volume(a: &WidePath, b: &WidePath) -> bool {
    let va = volume_root_for(a);
    let vb = volume_root_for(b);
    !va.is_empty() && va.eq_ignore_ascii_case(&vb)
}

fn volume_root_for(path: &WidePath) -> String {
    thread_local! {
        static VOL_CACHE: RefCell<std::collections::HashMap<WidePath, String>> =
            RefCell::new(std::collections::HashMap::with_capacity(32));
    }
    if let Some(cached) = VOL_CACHE.with(|c| c.borrow().get(path).cloned()) {
        return cached;
    }
    let resolved = {
        let ext = path.to_extended_wide_z();
        let mut buf = vec![0u16; ext.len().max(260) + 16];
        let ok = unsafe { GetVolumePathNameW(PCWSTR(ext.as_ptr()), &mut buf) };
        if ok.is_ok() {
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let raw = String::from_utf16_lossy(&buf[..len]);
            let clean = raw
                .strip_prefix(r"\\?\UNC\")
                .map(|r| format!(r"\\{r}"))
                .or_else(|| raw.strip_prefix(r"\\?\").map(str::to_string))
                .unwrap_or(raw);
            clean.to_ascii_lowercase()
        } else {
            let clean = strip_extended_prefix_string(path);
            let bytes = clean.as_bytes();
            if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                format!("{}:\\", (bytes[0] as char).to_ascii_lowercase())
            } else {
                String::new()
            }
        }
    };
    VOL_CACHE.with(|c| {
        let mut map = c.borrow_mut();
        if map.len() >= 64 {
            map.clear();
        }
        map.insert(path.clone(), resolved.clone());
    });
    resolved
}

fn parse_drag_pidl(path: &WidePath) -> Option<*mut ITEMIDLIST> {
    let clean = strip_extended_prefix_string(path);
    let clean_w: Vec<u16> = clean.encode_utf16().chain(Some(0)).collect();
    let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
    if unsafe { SHParseDisplayName(PCWSTR(clean_w.as_ptr()), None, &mut pidl, 0, None) }.is_ok()
        && !pidl.is_null()
    {
        return Some(pidl);
    }
    let ext = path.to_extended_wide_z();
    if unsafe { SHParseDisplayName(PCWSTR(ext.as_ptr()), None, &mut pidl, 0, None) }.is_ok()
        && !pidl.is_null()
    {
        return Some(pidl);
    }
    None
}

pub fn start_shell_drag(sources: &[WidePath]) -> Option<DROPEFFECT> {
    if sources.is_empty() {
        return None;
    }
    let mut pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(sources.len());
    for s in sources {
        if let Some(pidl) = parse_drag_pidl(s) {
            pidls.push(pidl);
        }
    }
    if pidls.is_empty() {
        return None;
    }
    let const_pidls: Vec<*const ITEMIDLIST> = pidls.iter().map(|&p| p as *const _).collect();
    unsafe {
        let arr_res = SHCreateShellItemArrayFromIDLists(&const_pidls);
        for p in pidls {
            ILFree(Some(p));
        }
        let Ok(arr) = arr_res else {
            return None;
        };
        let Ok(data_obj): Result<IDataObject> = arr.BindToHandler(None, &BHID_DataObject) else {
            return None;
        };
        let src_obj = windows::core::ComObject::new(LcDropSource);
        let src_iface: IDropSource = src_obj.to_interface();
        let mut eff = DROPEFFECT_NONE;
        let _ = DoDragDrop(
            &data_obj,
            &src_iface,
            DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
            &mut eff,
        );
        Some(eff)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drop_action_modifiers_and_link_support() {
        let src = vec![WidePath::from_str_lossless(r"C:\Temp\a.txt")];
        let dest_other = WidePath::from_str_lossless(r"C:\Other");
        let dest_same = WidePath::from_str_lossless(r"C:\Temp");
        let all = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;

        // Alt -> Link
        assert_eq!(
            resolve_drop_action(&src, &dest_other, MODIFIERKEYS_FLAGS(MK_ALT), all),
            Some(DropAction::Link)
        );
        // Ctrl+Shift -> Link (even in same parent!)
        assert_eq!(
            resolve_drop_action(
                &src,
                &dest_same,
                MODIFIERKEYS_FLAGS(MK_CONTROL.0 | MK_SHIFT.0),
                all
            ),
            Some(DropAction::Link)
        );
        // Ctrl -> Copy
        assert_eq!(
            resolve_drop_action(&src, &dest_other, MK_CONTROL, all),
            Some(DropAction::Copy)
        );
        // Shift -> Move
        assert_eq!(
            resolve_drop_action(&src, &dest_other, MK_SHIFT, all),
            Some(DropAction::Move)
        );
        // Same-volume default -> Move
        assert_eq!(
            resolve_drop_action(&src, &dest_other, MODIFIERKEYS_FLAGS(0), all),
            Some(DropAction::Move)
        );
    }

    #[test]
    fn volume_root_works_on_long_paths_and_link_drop_creates_shortcut() {
        let base = std::env::temp_dir().join(format!("lc-dnd-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let file = base.join("target.txt");
        std::fs::write(&file, b"hi").unwrap();

        let seg = "long_segment_0123456789abcdef_0123456789abcdef";
        let mut long_path = base.to_string_lossy().into_owned();
        for _ in 0..7 {
            long_path.push('\\');
            long_path.push_str(seg);
        }
        assert!(long_path.len() > 270);
        let wp_a = WidePath::from_os_str(file.as_os_str());
        let wp_long = WidePath::from_str_lossless(&long_path);
        assert!(same_volume(&wp_a, &wp_long));

        let dest_wp = WidePath::from_os_str(base.as_os_str());
        let created = execute_link_drop(&[wp_a], &dest_wp).expect("link drop");
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].display_name(), "target - Shortcut.lnk");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn simple_drop_target_hover_notifies_even_without_dest_and_skips_on_drop() {
        let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Option<POINT>>::new()));
        let events_cb = std::sync::Arc::clone(&events);
        let target = SimpleDropTarget::new(
            Box::new(|| true),
            Box::new(|_| None),
            Box::new(move |pt| {
                events_cb.lock().unwrap().push(pt);
            }),
            Box::new(|_| false),
        );
        *target.drag_sources.borrow_mut() = vec![WidePath::from_str_lossless(r"C:\Temp\a.txt")];
        let pt = POINTL { x: 120, y: 18 };
        let allowed = DROPEFFECT_COPY | DROPEFFECT_MOVE;

        let (action, dest) = target.compute_effect(MODIFIERKEYS_FLAGS(0), &pt, allowed, true);
        assert!(action.is_none());
        assert!(dest.is_none());
        {
            let recorded = events.lock().unwrap();
            assert_eq!(recorded.len(), 1);
            assert!(recorded[0].is_some());
            let p = recorded[0].unwrap();
            assert_eq!((p.x, p.y), (120, 18));
        }

        let (action2, dest2) = target.compute_effect(MODIFIERKEYS_FLAGS(0), &pt, allowed, false);
        assert!(action2.is_none());
        assert!(dest2.is_none());
        assert_eq!(
            events.lock().unwrap().len(),
            1,
            "Drop path (notify_hover=false) must not re-fire on_hover(Some(_))"
        );
    }
}
