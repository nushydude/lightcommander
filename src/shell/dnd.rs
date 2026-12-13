use crate::model::location::WidePath;
use crate::shell::clipboard::validate_transfer_targets;
use std::cell::RefCell;
use windows::Win32::Foundation::{
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, HWND, LPARAM, POINT, POINTL,
    S_OK,
};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::Storage::FileSystem::GetVolumePathNameW;
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE, DoDragDrop, IDropSource,
    IDropSource_Impl, IDropTarget, IDropTarget_Impl, ReleaseStgMedium,
};
use windows::Win32::System::SystemServices::{
    MK_CONTROL, MK_LBUTTON, MK_RBUTTON, MK_SHIFT, MODIFIERKEYS_FLAGS,
};
use windows::Win32::UI::Controls::{
    LIST_VIEW_ITEM_STATE_FLAGS, LVHITTESTINFO, LVIS_DROPHILITED, LVITEMW, LVM_HITTEST,
    LVM_SETITEMSTATE,
};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
use windows::core::{BOOL, HRESULT, PCWSTR, Result, implement};

const CF_HDROP_U16: u16 = 15;

pub type DropDispatchFn = Box<dyn Fn(Vec<WidePath>, WidePath, bool)>;
pub type ResolveDropFolderFn = Box<dyn Fn(Option<usize>) -> Option<WidePath>>;
pub type DropEligibilityFn = Box<dyn Fn() -> bool>;
pub type GatedDropDispatchFn =
    Box<dyn Fn(Vec<WidePath>, WidePath, bool, Option<IDataObject>) -> bool>;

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
    eligibility_fn: Option<DropEligibilityFn>,
    resolve_dest: ResolveDropFolderFn,
    on_drop: GatedDropDispatchFn,
    drag_sources: RefCell<Vec<WidePath>>,
    highlighted_row: RefCell<Option<usize>>,
}

impl LcDropTarget {
    pub fn new(
        listview_hwnd: HWND,
        resolve_dest: ResolveDropFolderFn,
        on_drop: DropDispatchFn,
    ) -> Self {
        Self {
            listview_hwnd,
            eligibility_fn: None,
            resolve_dest,
            on_drop: Box::new(move |sources, dest, is_move, _data_obj| {
                on_drop(sources, dest, is_move);
                true
            }),
            drag_sources: RefCell::new(Vec::new()),
            highlighted_row: RefCell::new(None),
        }
    }

    pub fn new_gated(
        listview_hwnd: HWND,
        eligibility_fn: DropEligibilityFn,
        resolve_dest: ResolveDropFolderFn,
        on_drop: GatedDropDispatchFn,
    ) -> Self {
        Self {
            listview_hwnd,
            eligibility_fn: Some(eligibility_fn),
            resolve_dest,
            on_drop,
            drag_sources: RefCell::new(Vec::new()),
            highlighted_row: RefCell::new(None),
        }
    }

    fn clear_highlight(&self) {
        if let Some(prev) = self.highlighted_row.borrow_mut().take() {
            set_row_drop_hilite(self.listview_hwnd, prev, false);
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
    ) -> (DROPEFFECT, Option<WidePath>) {
        if let Some(ref elig) = self.eligibility_fn
            && !elig()
        {
            self.clear_highlight();
            return (DROPEFFECT_NONE, None);
        }
        let sources = self.drag_sources.borrow();
        if sources.is_empty() {
            return (DROPEFFECT_NONE, None);
        }

        let row = self.hit_test_row(pt);
        let dest = (self.resolve_dest)(row);
        if let Some(r) = row {
            // Only highlight row if resolve_dest returned a subfolder for that row
            let cur_hilite = *self.highlighted_row.borrow();
            if cur_hilite != Some(r) {
                self.clear_highlight();
                if dest.is_some() {
                    set_row_drop_hilite(self.listview_hwnd, r, true);
                    *self.highlighted_row.borrow_mut() = Some(r);
                }
            }
        } else {
            self.clear_highlight();
        }

        let Some(ref dest_path) = dest else {
            return (DROPEFFECT_NONE, None);
        };

        // Determine desired effect: Ctrl -> Copy, Shift -> Move, else same-volume Move / cross-volume Copy
        let want_copy = (grfkeystate.0 & MK_CONTROL.0) != 0;
        let want_move = (grfkeystate.0 & MK_SHIFT.0) != 0;
        let mut is_move = if want_copy && !want_move {
            false
        } else if want_move && !want_copy {
            true
        } else {
            same_volume(&sources[0], dest_path)
        };

        // Constrain by allowed mask
        if is_move && (allowed.0 & DROPEFFECT_MOVE.0) == 0 {
            if (allowed.0 & DROPEFFECT_COPY.0) != 0 {
                is_move = false;
            } else {
                return (DROPEFFECT_NONE, None);
            }
        }
        if !is_move && (allowed.0 & DROPEFFECT_COPY.0) == 0 {
            if (allowed.0 & DROPEFFECT_MOVE.0) != 0 {
                is_move = true;
            } else {
                return (DROPEFFECT_NONE, None);
            }
        }

        if validate_transfer_targets(&sources, dest_path, is_move).is_err() {
            return (DROPEFFECT_NONE, None);
        }

        let eff = if is_move {
            DROPEFFECT_MOVE
        } else {
            DROPEFFECT_COPY
        };
        (eff, dest)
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
        let paths = pdataobj
            .as_ref()
            .map(extract_hdrop_paths)
            .unwrap_or_default();
        *self.drag_sources.borrow_mut() = paths;
        let allowed = unsafe { *pdweffect };
        let (eff, _) = self.compute_effect(grfkeystate, pt, allowed);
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
        let allowed = unsafe { *pdweffect };
        let (eff, _) = self.compute_effect(grfkeystate, pt, allowed);
        unsafe {
            *pdweffect = eff;
        }
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        self.clear_highlight();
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
        let paths = pdataobj
            .as_ref()
            .map(extract_hdrop_paths)
            .unwrap_or_default();
        *self.drag_sources.borrow_mut() = paths;
        let allowed = unsafe { *pdweffect };
        let (eff, dest) = self.compute_effect(grfkeystate, pt, allowed);
        let sources = std::mem::take(&mut *self.drag_sources.borrow_mut());
        let mut final_eff = eff;
        if eff != DROPEFFECT_NONE
            && let Some(dest_dir) = dest
        {
            let data_obj = pdataobj.as_ref().cloned();
            let dispatched = (self.on_drop)(sources, dest_dir, eff == DROPEFFECT_MOVE, data_obj);
            if !dispatched || eff == DROPEFFECT_MOVE {
                final_eff = DROPEFFECT_NONE;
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
    let p_z = path.to_wide_z();
    let mut buf = [0u16; 260];
    let ok = unsafe { GetVolumePathNameW(PCWSTR(p_z.as_ptr()), &mut buf) };
    if ok.is_ok() {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len]).to_ascii_lowercase()
    } else {
        String::new()
    }
}

pub fn start_shell_drag(sources: &[WidePath]) -> Option<DROPEFFECT> {
    if sources.is_empty() {
        return None;
    }
    // Build parent IShellItem + child PIDLs? Actually SHCreateDataObject takes parent pidl + child apidl,
    // OR SHCreateShellItemArrayFromIDLists -> IDataObject! Even simpler: create IShellItemArray via
    // SHCreateShellItemArrayFromIDLists and bind BHID_DataObject!
    let mut pidls = Vec::with_capacity(sources.len());
    for s in sources {
        let s_z = s.to_wide_z();
        let pidl = unsafe { windows::Win32::UI::Shell::ILCreateFromPathW(PCWSTR(s_z.as_ptr())) };
        if !pidl.is_null() {
            pidls.push(pidl as *const _);
        }
    }
    if pidls.is_empty() {
        return None;
    }
    unsafe {
        let arr_res = windows::Win32::UI::Shell::SHCreateShellItemArrayFromIDLists(&pidls);
        for p in pidls {
            windows::Win32::UI::Shell::ILFree(Some(p as *mut _));
        }
        let Ok(arr) = arr_res else {
            return None;
        };
        let Ok(data_obj): Result<IDataObject> =
            arr.BindToHandler(None, &windows::Win32::UI::Shell::BHID_DataObject)
        else {
            return None;
        };
        let src_obj = windows::core::ComObject::new(LcDropSource);
        let src_iface: IDropSource = src_obj.to_interface();
        let mut eff = DROPEFFECT_NONE;
        let _ = DoDragDrop(
            &data_obj,
            &src_iface,
            DROPEFFECT_COPY | DROPEFFECT_MOVE,
            &mut eff,
        );
        Some(eff)
    }
}
