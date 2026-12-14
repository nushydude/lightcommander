use crate::model::entry::{
    EntryRecord, FILE_ATTR_DIRECTORY, RawBatch, RecycleItemMeta, compute_ext_offset,
};
use crate::model::location::WidePath;
use crate::shell::file_ops::strip_extended_prefix_string;
use crate::shell::ops_sta::{ItemOutcome, ItemStatus};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{HWND, PROPERTYKEY, S_OK};
use windows::Win32::Storage::FileSystem::GetFileAttributesW;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::SystemServices::{SFGAO_FOLDER, SFGAO_STREAM};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CMF_NORMAL, CMINVOKECOMMANDINFOEX, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
    FOLDERID_RecycleBinFolder, FileOperation, IContextMenu, IEnumIDList, IFileOperation,
    IShellFolder, IShellItem, IShellItem2, SEE_MASK_FLAG_NO_UI, SEE_MASK_UNICODE, SHBindToObject,
    SHCONTF_FOLDERS, SHCONTF_INCLUDEHIDDEN, SHCONTF_NONFOLDERS, SHCreateItemWithParent,
    SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND, SHEmptyRecycleBinW,
    SHGetKnownFolderIDList, SHQUERYRBINFO, SHQueryRecycleBinW, SIGDN_DESKTOPABSOLUTEPARSING,
    SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY,
};
use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, SW_SHOWNORMAL};
use windows::core::{GUID, PCSTR, PCWSTR, PWSTR, s, w};

const PKEY_RECYCLE_DELETED_FROM: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9b174b33_40ff_11d2_a27e_00c04fc30871),
    pid: 2,
};

const PKEY_RECYCLE_DATE_DELETED: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9b174b33_40ff_11d2_a27e_00c04fc30871),
    pid: 3,
};

const PKEY_SIZE: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac),
    pid: 12,
};

const INVALID_FILE_ATTRS: u32 = u32::MAX;
const E_UNEXPECTED_HR: i32 = 0x8000_FFFFu32 as i32;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RecycleBinSummary {
    pub item_count: u64,
    pub total_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedRecycleI {
    pub file_size: u64,
    pub deleted_ft: u64,
    pub original_path: WidePath,
}

struct ComStaGuard(bool);

impl ComStaGuard {
    fn enter() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self(hr == S_OK || hr.0 == 1)
    }
}

impl Drop for ComStaGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct OwnedPidl(*mut ITEMIDLIST);

impl Drop for OwnedPidl {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CoTaskMemFree(Some(self.0 as *const _));
            }
        }
    }
}

pub fn companion_i_path(recycle_path: &WidePath) -> Option<WidePath> {
    let fname = recycle_path.file_name_u16();
    if fname.len() < 3 {
        return None;
    }
    let dollar = b'$' as u16;
    let r_lo = b'r' as u16;
    let r_hi = b'R' as u16;
    if fname[0] != dollar || (fname[1] != r_lo && fname[1] != r_hi) {
        return None;
    }
    let parent = recycle_path.parent()?;
    let mut i_name = Vec::with_capacity(fname.len());
    i_name.push(dollar);
    i_name.push(b'I' as u16);
    i_name.extend_from_slice(&fname[2..]);
    Some(parent.join_child(&i_name))
}

pub fn parse_recycle_i_file(bytes: &[u8]) -> Option<ParsedRecycleI> {
    if bytes.len() < 24 {
        return None;
    }
    let version = u64::from_le_bytes(bytes[0..8].try_into().ok()?);
    let file_size = u64::from_le_bytes(bytes[8..16].try_into().ok()?);
    let deleted_ft = u64::from_le_bytes(bytes[16..24].try_into().ok()?);
    match version {
        1 => {
            if bytes.len() < 24 + 520 {
                return None;
            }
            let raw = &bytes[24..24 + 520];
            let units = decode_utf16_until_nul(raw);
            if units.is_empty() {
                return None;
            }
            Some(ParsedRecycleI {
                file_size,
                deleted_ft,
                original_path: WidePath::from_slice(&units),
            })
        }
        2 => {
            if bytes.len() < 28 {
                return None;
            }
            let char_count = u32::from_le_bytes(bytes[24..28].try_into().ok()?) as usize;
            let byte_len = char_count.checked_mul(2)?;
            if char_count == 0 || bytes.len() < 28 + byte_len {
                return None;
            }
            let raw = &bytes[28..28 + byte_len];
            let units = decode_utf16_until_nul(raw);
            if units.is_empty() {
                return None;
            }
            Some(ParsedRecycleI {
                file_size,
                deleted_ft,
                original_path: WidePath::from_slice(&units),
            })
        }
        _ => None,
    }
}

fn decode_utf16_until_nul(raw: &[u8]) -> Vec<u16> {
    let mut units = Vec::with_capacity(raw.len() / 2);
    for chunk in raw.chunks_exact(2) {
        let u = u16::from_le_bytes([chunk[0], chunk[1]]);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    units
}

fn read_companion_i_meta(recycle_path: &WidePath) -> Option<ParsedRecycleI> {
    let i_path = companion_i_path(recycle_path)?;
    let bytes = std::fs::read(i_path.to_os_string()).ok()?;
    if bytes.len() > 64 * 1024 {
        return None;
    }
    parse_recycle_i_file(&bytes)
}

pub fn query_recycle_bin_info() -> RecycleBinSummary {
    let _com = ComStaGuard::enter();
    let mut info = SHQUERYRBINFO {
        cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    let hr = unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut info) };
    if hr.is_ok() {
        RecycleBinSummary {
            item_count: info.i64NumItems.max(0) as u64,
            total_bytes: info.i64Size.max(0) as u64,
        }
    } else {
        RecycleBinSummary::default()
    }
}

fn bind_recycle_bin_folder() -> Result<IShellFolder, String> {
    let pidl_rb = unsafe { SHGetKnownFolderIDList(&FOLDERID_RecycleBinFolder, 0, None) }
        .map_err(|e| format!("Failed to locate Recycle Bin: {}", e.message()))?;
    let _pidl_guard = OwnedPidl(pidl_rb);
    unsafe { SHBindToObject::<_, _, IShellFolder>(None, pidl_rb, None) }
        .map_err(|e| format!("Failed to open Recycle Bin folder: {}", e.message()))
}

unsafe fn take_pwstr_wide(pw: PWSTR) -> Option<WidePath> {
    if pw.0.is_null() {
        return None;
    }
    let mut len = 0usize;
    unsafe {
        while *pw.0.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(pw.0, len);
        let wp = WidePath::from_slice(slice);
        CoTaskMemFree(Some(pw.0 as *const _));
        Some(wp)
    }
}

unsafe fn item_display_name(
    item: &IShellItem,
    sigdn: windows::Win32::UI::Shell::SIGDN,
) -> Option<WidePath> {
    let pw = unsafe { item.GetDisplayName(sigdn) }.ok()?;
    unsafe { take_pwstr_wide(pw) }
}

unsafe fn item2_display_name(
    item: &IShellItem2,
    sigdn: windows::Win32::UI::Shell::SIGDN,
) -> Option<WidePath> {
    let pw = unsafe { item.GetDisplayName(sigdn) }.ok()?;
    unsafe { take_pwstr_wide(pw) }
}

pub fn enumerate_recycle_bin_batch(cancel: &Arc<AtomicBool>) -> Result<RawBatch, String> {
    if cancel.load(Ordering::Acquire) {
        return Ok(RawBatch {
            name_arena: Vec::new(),
            entries: Vec::new(),
            recycle_meta: Some(Vec::new()),
        });
    }
    let _com = ComStaGuard::enter();
    let folder = bind_recycle_bin_folder()?;

    let mut enum_id: Option<IEnumIDList> = None;
    let flags = (SHCONTF_FOLDERS.0 | SHCONTF_NONFOLDERS.0 | SHCONTF_INCLUDEHIDDEN.0) as u32;
    let hr = unsafe { folder.EnumObjects(HWND::default(), flags, &mut enum_id) };
    if hr.is_err() {
        return Err(format!("Failed to enumerate Recycle Bin: {}", hr.message()));
    }
    let Some(enum_id) = enum_id else {
        return Ok(RawBatch {
            name_arena: Vec::new(),
            entries: Vec::new(),
            recycle_meta: Some(Vec::new()),
        });
    };

    let mut batch = RawBatch {
        name_arena: Vec::new(),
        entries: Vec::new(),
        recycle_meta: Some(Vec::new()),
    };

    loop {
        if cancel.load(Ordering::Acquire) {
            break;
        }
        let mut pidl_raw: *mut ITEMIDLIST = std::ptr::null_mut();
        let mut fetched = 0u32;
        let next_hr =
            unsafe { enum_id.Next(std::slice::from_mut(&mut pidl_raw), Some(&mut fetched)) };
        if next_hr != S_OK || fetched == 0 || pidl_raw.is_null() {
            break;
        }
        let _child_guard = OwnedPidl(pidl_raw);

        let Ok(item) =
            (unsafe { SHCreateItemWithParent::<_, IShellItem2>(None, &folder, pidl_raw) })
        else {
            continue;
        };

        let Some(recycle_path) = (unsafe {
            item2_display_name(&item, SIGDN_FILESYSPATH)
                .or_else(|| item2_display_name(&item, SIGDN_DESKTOPABSOLUTEPARSING))
        }) else {
            continue;
        };

        let sfgao = unsafe { item.GetAttributes(SFGAO_FOLDER | SFGAO_STREAM) }.unwrap_or_default();
        let is_dir = (sfgao & SFGAO_FOLDER) != Default::default()
            && (sfgao & SFGAO_STREAM) == Default::default();

        let i_meta = read_companion_i_meta(&recycle_path);

        let name_u16: Vec<u16> = if let Some(ref im) = i_meta {
            let fn_slice = im.original_path.file_name_u16();
            if !fn_slice.is_empty() {
                fn_slice.to_vec()
            } else {
                unsafe { item2_display_name(&item, SIGDN_NORMALDISPLAY) }
                    .map(|w| w.as_slice().to_vec())
                    .unwrap_or_default()
            }
        } else {
            unsafe { item2_display_name(&item, SIGDN_NORMALDISPLAY) }
                .map(|w| w.as_slice().to_vec())
                .unwrap_or_default()
        };
        if name_u16.is_empty() {
            continue;
        }

        let original_dir = i_meta
            .as_ref()
            .and_then(|im| im.original_path.parent())
            .or_else(|| unsafe {
                item.GetString(&PKEY_RECYCLE_DELETED_FROM)
                    .ok()
                    .and_then(|pw| take_pwstr_wide(pw))
            })
            .unwrap_or_else(|| WidePath::from_str_lossless(""));

        let deleted_ft = i_meta
            .as_ref()
            .map(|im| im.deleted_ft)
            .filter(|&ft| ft != 0)
            .or_else(|| unsafe {
                item.GetFileTime(&PKEY_RECYCLE_DATE_DELETED)
                    .ok()
                    .map(|ft| ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64))
            })
            .unwrap_or(0);

        let size = if is_dir {
            0
        } else {
            i_meta
                .as_ref()
                .map(|im| im.file_size)
                .or_else(|| unsafe { item.GetUInt64(&PKEY_SIZE).ok() })
                .unwrap_or(0)
        };

        let (Ok(off), Ok(len)) = (
            u32::try_from(batch.name_arena.len()),
            u16::try_from(name_u16.len()),
        ) else {
            continue;
        };
        batch.name_arena.extend_from_slice(&name_u16);
        batch.entries.push(EntryRecord {
            name_offset: off,
            name_len: len,
            ext_offset: compute_ext_offset(&name_u16, is_dir),
            attrs: if is_dir { FILE_ATTR_DIRECTORY } else { 0x20 },
            reparse_tag: 0,
            size,
            modified_ft: deleted_ft,
        });
        if let Some(ref mut meta) = batch.recycle_meta {
            meta.push(RecycleItemMeta {
                recycle_path,
                original_dir,
            });
        }
    }

    Ok(batch)
}

fn collect_matching_recycle_pidls(
    folder: &IShellFolder,
    targets: &[WidePath],
) -> Result<Vec<(WidePath, OwnedPidl)>, String> {
    let want: HashSet<String> = targets
        .iter()
        .map(|p| strip_extended_prefix_string(p).to_ascii_lowercase())
        .collect();
    if want.is_empty() {
        return Ok(Vec::new());
    }
    let mut enum_id: Option<IEnumIDList> = None;
    let flags = (SHCONTF_FOLDERS.0 | SHCONTF_NONFOLDERS.0 | SHCONTF_INCLUDEHIDDEN.0) as u32;
    let hr = unsafe { folder.EnumObjects(HWND::default(), flags, &mut enum_id) };
    if hr.is_err() {
        return Err(format!("Failed to enumerate Recycle Bin: {}", hr.message()));
    }
    let Some(enum_id) = enum_id else {
        return Ok(Vec::new());
    };

    let mut matched = Vec::new();
    loop {
        let mut pidl_raw: *mut ITEMIDLIST = std::ptr::null_mut();
        let mut fetched = 0u32;
        let next_hr =
            unsafe { enum_id.Next(std::slice::from_mut(&mut pidl_raw), Some(&mut fetched)) };
        if next_hr != S_OK || fetched == 0 || pidl_raw.is_null() {
            break;
        }
        let guard = OwnedPidl(pidl_raw);
        let Ok(item) = (unsafe { SHCreateItemWithParent::<_, IShellItem>(None, folder, pidl_raw) })
        else {
            continue;
        };
        let Some(rp) = (unsafe {
            item_display_name(&item, SIGDN_FILESYSPATH)
                .or_else(|| item_display_name(&item, SIGDN_DESKTOPABSOLUTEPARSING))
        }) else {
            continue;
        };
        let key = strip_extended_prefix_string(&rp).to_ascii_lowercase();
        if want.contains(&key) {
            matched.push((rp, guard));
        }
    }
    Ok(matched)
}

fn path_exists_on_disk(path: &WidePath) -> bool {
    let ext = path.to_extended_wide_z();
    let attrs = unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) };
    attrs != INVALID_FILE_ATTRS
}

pub fn restore_recycle_items_sta(
    recycle_paths: &[WidePath],
    owner: HWND,
    cancel: &Arc<AtomicBool>,
) -> (Vec<ItemOutcome>, Vec<WidePath>, Option<String>) {
    let _com = ComStaGuard::enter();
    if cancel.load(Ordering::Acquire) {
        let outcomes = recycle_paths
            .iter()
            .map(|p| ItemOutcome {
                source: p.to_string_lossy(),
                destination: None,
                status: ItemStatus::Cancelled,
            })
            .collect();
        return (outcomes, Vec::new(), None);
    }

    let mut affected_dirs = Vec::new();
    let mut restored_destinations: Vec<Option<WidePath>> = Vec::with_capacity(recycle_paths.len());
    for rp in recycle_paths {
        let meta = read_companion_i_meta(rp);
        let orig_dir = meta.as_ref().and_then(|im| im.original_path.parent());
        if let Some(ref d) = orig_dir
            && !affected_dirs.contains(d)
        {
            affected_dirs.push(d.clone());
        }
        restored_destinations.push(meta.map(|im| im.original_path));
    }

    let folder = match bind_recycle_bin_folder() {
        Ok(f) => f,
        Err(msg) => {
            let outcomes = recycle_paths
                .iter()
                .map(|p| ItemOutcome {
                    source: p.to_string_lossy(),
                    destination: None,
                    status: ItemStatus::Failed(-1),
                })
                .collect();
            return (outcomes, affected_dirs, Some(msg));
        }
    };

    let matched = match collect_matching_recycle_pidls(&folder, recycle_paths) {
        Ok(m) => m,
        Err(msg) => {
            let outcomes = recycle_paths
                .iter()
                .map(|p| ItemOutcome {
                    source: p.to_string_lossy(),
                    destination: None,
                    status: ItemStatus::Failed(-1),
                })
                .collect();
            return (outcomes, affected_dirs, Some(msg));
        }
    };

    if matched.is_empty() {
        let outcomes = recycle_paths
            .iter()
            .map(|p| ItemOutcome {
                source: p.to_string_lossy(),
                destination: None,
                status: ItemStatus::Failed(-1),
            })
            .collect();
        return (
            outcomes,
            affected_dirs,
            Some("Selected items could not be found in the Recycle Bin.".to_string()),
        );
    }

    let pidl_ptrs: Vec<*const ITEMIDLIST> = matched.iter().map(|(_, p)| p.0 as *const _).collect();
    let invoke_res: windows::core::Result<()> = (|| unsafe {
        let ctx: IContextMenu = folder.GetUIObjectOf(owner, &pidl_ptrs, None)?;
        let hmenu = CreatePopupMenu()?;
        let q_res = ctx.QueryContextMenu(hmenu, 0, 1, 0x7FFF, CMF_NORMAL);
        let res = if q_res.is_err() {
            Err(windows::core::Error::from(q_res))
        } else {
            let mut fmask = SEE_MASK_UNICODE;
            if owner.0.is_null() {
                fmask |= SEE_MASK_FLAG_NO_UI;
            }
            let ici = CMINVOKECOMMANDINFOEX {
                cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                fMask: fmask,
                hwnd: owner,
                lpVerb: PCSTR(s!("undelete").as_ptr()),
                lpVerbW: w!("undelete"),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            ctx.InvokeCommand(&ici as *const _ as *const _)
        };
        let _ = DestroyMenu(hmenu);
        res
    })();

    let matched_set: HashSet<String> = matched
        .iter()
        .map(|(rp, _)| strip_extended_prefix_string(rp).to_ascii_lowercase())
        .collect();

    let mut outcomes = Vec::with_capacity(recycle_paths.len());
    let err_msg = invoke_res
        .as_ref()
        .err()
        .map(|e| format!("Restore failed: {}", e.message()));

    for (idx, rp) in recycle_paths.iter().enumerate() {
        let key = strip_extended_prefix_string(rp).to_ascii_lowercase();
        let dest = restored_destinations
            .get(idx)
            .and_then(|d| d.as_ref())
            .map(|d| d.to_string_lossy());
        let status = if !matched_set.contains(&key) {
            ItemStatus::Failed(-1)
        } else if invoke_res.is_ok() && !path_exists_on_disk(rp) {
            ItemStatus::Completed
        } else if let Err(ref e) = invoke_res {
            ItemStatus::Failed(e.code().0)
        } else {
            ItemStatus::Skipped
        };
        outcomes.push(ItemOutcome {
            source: rp.to_string_lossy(),
            destination: dest,
            status,
        });
    }

    (outcomes, affected_dirs, err_msg)
}

pub fn delete_recycle_items_sta(
    recycle_paths: &[WidePath],
    owner: HWND,
    cancel: &Arc<AtomicBool>,
) -> (Vec<ItemOutcome>, Option<String>) {
    let _com = ComStaGuard::enter();
    if cancel.load(Ordering::Acquire) {
        let outcomes = recycle_paths
            .iter()
            .map(|p| ItemOutcome {
                source: p.to_string_lossy(),
                destination: None,
                status: ItemStatus::Cancelled,
            })
            .collect();
        return (outcomes, None);
    }

    let folder = match bind_recycle_bin_folder() {
        Ok(f) => f,
        Err(msg) => {
            let outcomes = recycle_paths
                .iter()
                .map(|p| ItemOutcome {
                    source: p.to_string_lossy(),
                    destination: None,
                    status: ItemStatus::Failed(-1),
                })
                .collect();
            return (outcomes, Some(msg));
        }
    };

    let matched = match collect_matching_recycle_pidls(&folder, recycle_paths) {
        Ok(m) => m,
        Err(msg) => {
            let outcomes = recycle_paths
                .iter()
                .map(|p| ItemOutcome {
                    source: p.to_string_lossy(),
                    destination: None,
                    status: ItemStatus::Failed(-1),
                })
                .collect();
            return (outcomes, Some(msg));
        }
    };

    let run_res: windows::core::Result<()> = (|| unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        if !owner.0.is_null() {
            op.SetOwnerWindow(owner)?;
        }
        op.SetOperationFlags(FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI)?;
        for (_, pidl) in &matched {
            let item: IShellItem = SHCreateItemWithParent(None, &folder, pidl.0)?;
            op.DeleteItem(&item, None)?;
        }
        op.PerformOperations()
    })();

    let matched_set: HashSet<String> = matched
        .iter()
        .map(|(rp, _)| strip_extended_prefix_string(rp).to_ascii_lowercase())
        .collect();
    let err_msg = run_res
        .as_ref()
        .err()
        .map(|e| format!("Failed to delete Recycle Bin items: {}", e.message()));

    let outcomes = recycle_paths
        .iter()
        .map(|rp| {
            let key = strip_extended_prefix_string(rp).to_ascii_lowercase();
            let status = if !matched_set.contains(&key) {
                ItemStatus::Failed(-1)
            } else if run_res.is_ok() && !path_exists_on_disk(rp) {
                ItemStatus::Completed
            } else if let Err(ref e) = run_res {
                ItemStatus::Failed(e.code().0)
            } else {
                ItemStatus::Failed(-1)
            };
            ItemOutcome {
                source: rp.to_string_lossy(),
                destination: None,
                status,
            }
        })
        .collect();

    (outcomes, err_msg)
}

pub fn empty_recycle_bin_sta(owner: HWND) -> Result<(), String> {
    let _com = ComStaGuard::enter();
    let owner_opt = if owner.0.is_null() { None } else { Some(owner) };
    let hr = unsafe {
        SHEmptyRecycleBinW(
            owner_opt,
            PCWSTR::null(),
            SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND,
        )
    };
    match hr {
        Ok(()) => Ok(()),
        Err(e) if e.code().0 == E_UNEXPECTED_HR => Ok(()),
        Err(e) => Err(format!("Failed to empty Recycle Bin: {}", e.message())),
    }
}

pub fn open_recycle_bin_in_explorer() -> Result<(), String> {
    std::process::Command::new("explorer.exe")
        .arg("shell:RecycleBinFolder")
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to open Recycle Bin in File Explorer: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_recycle_i_v1_and_v2_headers_and_companion_path() {
        let rp = WidePath::from_str_lossless(r"C:\$Recycle.Bin\S-1-5-21-1000\$RABC123.txt");
        let ip = companion_i_path(&rp).expect("companion $I path");
        assert_eq!(
            ip.to_string_lossy(),
            r"C:\$Recycle.Bin\S-1-5-21-1000\$IABC123.txt"
        );
        assert_eq!(
            companion_i_path(&WidePath::from_str_lossless(r"C:\Temp\plain.txt")),
            None
        );

        // Version 2 header
        let orig = r"C:\Users\Alex\Documents\report.pdf";
        let orig_u16: Vec<u16> = orig.encode_utf16().chain(Some(0)).collect();
        let mut v2 = Vec::new();
        v2.extend_from_slice(&2u64.to_le_bytes());
        v2.extend_from_slice(&4096u64.to_le_bytes());
        v2.extend_from_slice(&133_500_000_000_000_000u64.to_le_bytes());
        v2.extend_from_slice(&(orig_u16.len() as u32).to_le_bytes());
        for u in &orig_u16 {
            v2.extend_from_slice(&u.to_le_bytes());
        }
        let parsed_v2 = parse_recycle_i_file(&v2).expect("parse v2 $I");
        assert_eq!(parsed_v2.file_size, 4096);
        assert_eq!(parsed_v2.deleted_ft, 133_500_000_000_000_000);
        assert_eq!(parsed_v2.original_path.to_string_lossy(), orig);

        // Version 1 header (fixed 260 UTF-16LE chars)
        let mut v1 = Vec::new();
        v1.extend_from_slice(&1u64.to_le_bytes());
        v1.extend_from_slice(&512u64.to_le_bytes());
        v1.extend_from_slice(&987654u64.to_le_bytes());
        let mut fixed = vec![0u16; 260];
        let v1_u16: Vec<u16> = r"D:\Data\old.csv".encode_utf16().collect();
        fixed[..v1_u16.len()].copy_from_slice(&v1_u16);
        for u in fixed {
            v1.extend_from_slice(&u.to_le_bytes());
        }
        let parsed_v1 = parse_recycle_i_file(&v1).expect("parse v1 $I");
        assert_eq!(parsed_v1.file_size, 512);
        assert_eq!(parsed_v1.deleted_ft, 987654);
        assert_eq!(
            parsed_v1.original_path.to_string_lossy(),
            r"D:\Data\old.csv"
        );
    }

    #[test]
    fn live_recycle_enumerate_restore_and_delete_round_trip() {
        use crate::shell::ops_sta::{OpsStaHost, WriteVerb};
        use std::time::{Duration, Instant};

        let root = std::env::temp_dir().join(format!(
            "lc-rb-roundtrip-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let root_canon = std::fs::canonicalize(&root).unwrap_or(root);
        let root_wp = WidePath::from_os_str(root_canon.as_os_str());
        let root = std::path::PathBuf::from(root_wp.to_os_string());

        let f_restore = root.join("restore_me.txt");
        let f_delete = root.join("purge_me.txt");
        std::fs::write(&f_restore, b"keep-payload").unwrap();
        std::fs::write(&f_delete, b"purge-payload").unwrap();

        let wp_restore = WidePath::from_os_str(f_restore.as_os_str());
        let wp_delete = WidePath::from_os_str(f_delete.as_os_str());

        let host = OpsStaHost::start();
        host.submit(
            WriteVerb::Recycle,
            vec![wp_restore.clone(), wp_delete.clone()],
            None,
            false,
            HWND::default(),
        )
        .expect("submit recycle");

        let wait_op = || {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if !host.is_busy()
                    && let Some(r) = host.pop_result()
                {
                    return r;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("timed out waiting for OpsStaHost");
        };

        let rec_res = wait_op();
        assert_eq!(rec_res.summary_counts().0, 2);
        assert!(!f_restore.exists());
        assert!(!f_delete.exists());

        let cancel = Arc::new(AtomicBool::new(false));
        let batch = enumerate_recycle_bin_batch(&cancel).expect("enumerate recycle bin");
        let meta = batch.recycle_meta.as_ref().expect("recycle_meta");

        let find_rec = |target_name: &str| -> Option<WidePath> {
            for (i, rec) in batch.entries.iter().enumerate() {
                let s = rec.name_offset as usize;
                let e = s + rec.name_len as usize;
                let n = String::from_utf16_lossy(&batch.name_arena[s..e]);
                if n.eq_ignore_ascii_case(target_name)
                    && meta[i]
                        .original_dir
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&root_wp.to_string_lossy())
                {
                    assert_ne!(rec.modified_ft, 0);
                    return Some(meta[i].recycle_path.clone());
                }
            }
            None
        };

        let rb_restore = find_rec("restore_me.txt").expect("find restore_me.txt in Recycle Bin");
        let rb_delete = find_rec("purge_me.txt").expect("find purge_me.txt in Recycle Bin");

        // Restore first file
        host.submit(
            WriteVerb::RestoreRecycle,
            vec![rb_restore],
            None,
            false,
            HWND::default(),
        )
        .expect("submit restore");
        let restore_res = wait_op();
        assert_eq!(restore_res.summary_counts().0, 1);
        assert_eq!(std::fs::read(&f_restore).unwrap(), b"keep-payload");

        // Permanently delete second file from Recycle Bin
        host.submit(
            WriteVerb::DeleteFromRecycle,
            vec![rb_delete.clone()],
            None,
            false,
            HWND::default(),
        )
        .expect("submit delete from recycle");
        let del_res = wait_op();
        assert_eq!(del_res.summary_counts().0, 1);

        let batch_after = enumerate_recycle_bin_batch(&cancel).expect("enumerate after delete");
        let still_there = batch_after
            .recycle_meta
            .as_ref()
            .unwrap()
            .iter()
            .any(|m| m.recycle_path == rb_delete);
        assert!(!still_there);

        host.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }
}
