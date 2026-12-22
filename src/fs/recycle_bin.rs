use crate::fs::drives::{DRIVE_FIXED, DRIVE_REMOVABLE, system_drive_letter};
use crate::metrics::{qpc_now, ticks_to_us};
use crate::model::entry::{
    EntryRecord, FILE_ATTR_DIRECTORY, RawBatch, RecycleItemMeta, compute_ext_offset,
};
use crate::model::location::WidePath;
use crate::shell::file_ops::{query_file_identity, strip_extended_prefix_string};
use crate::shell::ops_sta::{ItemOutcome, ItemStatus};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_NOT_FOUND, ERROR_PATH_NOT_FOUND, HANDLE, HWND,
    PROPERTYKEY, S_OK,
};
use windows::Win32::Security::{
    GetSidIdentifierAuthority, GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation,
    TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_SEQUENTIAL_SCAN, FILE_GENERIC_READ, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic, FindExSearchNameMatch,
    FindFirstFileExW, FindNextFileW, GetDriveTypeW, GetFileAttributesW, GetLogicalDrives,
    OPEN_EXISTING, ReadFile, WIN32_FIND_DATAW,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::SystemServices::{SFGAO_FOLDER, SFGAO_STREAM};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CMF_NORMAL, CMINVOKECOMMANDINFOEX, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
    FOLDERID_RecycleBinFolder, FileOperation, IContextMenu, IEnumIDList, IFileOperation,
    IShellFolder, IShellItem, IShellItem2, SEE_MASK_FLAG_NO_UI, SEE_MASK_INVOKEIDLIST,
    SEE_MASK_UNICODE, SHBindToObject, SHCNE_UPDATEDIR, SHCNE_UPDATEITEM, SHCNF_IDLIST,
    SHCONTF_FOLDERS, SHCONTF_INCLUDEHIDDEN, SHCONTF_NONFOLDERS, SHChangeNotify,
    SHCreateItemWithParent, SHELLEXECUTEINFOW, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI,
    SHERB_NOSOUND, SHEmptyRecycleBinW, SHGetKnownFolderIDList, SHQUERYRBINFO, SHQueryRecycleBinW,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY, ShellExecuteExW,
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
    for chunk in raw.as_chunks::<2>().0 {
        let u = u16::from_le_bytes(*chunk);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    units
}

fn read_companion_i_meta(recycle_path: &WidePath) -> Option<ParsedRecycleI> {
    let i_path = companion_i_path(recycle_path)?;
    let bytes = read_small_file_wide(&i_path)?;
    parse_recycle_i_file(&bytes)
}

#[allow(dead_code)]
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

#[allow(dead_code)]
pub fn is_recycle_bin_empty() -> bool {
    query_recycle_bin_info().item_count == 0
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

pub fn format_sid_parts(authority: [u8; 6], sub_authorities: &[u32]) -> String {
    let auth_val = ((authority[0] as u64) << 40)
        | ((authority[1] as u64) << 32)
        | ((authority[2] as u64) << 24)
        | ((authority[3] as u64) << 16)
        | ((authority[4] as u64) << 8)
        | (authority[5] as u64);
    let mut out = format!("S-1-{auth_val}");
    for sub in sub_authorities {
        out.push('-');
        out.push_str(&sub.to_string());
    }
    out
}

fn current_user_sid_string() -> Option<String> {
    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.ok()?;
    let _token_guard = HandleGuard(token);

    let mut needed = 0u32;
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut needed) };
    if needed < std::mem::size_of::<TOKEN_USER>() as u32 || needed > 64 * 1024 {
        return None;
    }
    let mut buf = vec![0u8; needed as usize];
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut _),
            needed,
            &mut needed,
        )
    }
    .ok()?;

    let user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
    let psid = user.User.Sid;
    if psid.0.is_null() {
        return None;
    }
    let auth_ptr = unsafe { GetSidIdentifierAuthority(psid) };
    let cnt_ptr = unsafe { GetSidSubAuthorityCount(psid) };
    if auth_ptr.is_null() || cnt_ptr.is_null() {
        return None;
    }
    let auth = unsafe { (*auth_ptr).Value };
    let count = unsafe { *cnt_ptr } as u32;
    let mut subs = Vec::with_capacity(count as usize);
    for idx in 0..count {
        let sub_ptr = unsafe { GetSidSubAuthority(psid, idx) };
        if sub_ptr.is_null() {
            return None;
        }
        subs.push(unsafe { *sub_ptr });
    }
    Some(format_sid_parts(auth, &subs))
}

fn recycle_bin_candidate_drives() -> Vec<WidePath> {
    let mask = unsafe { GetLogicalDrives() };
    let sys_letter = system_drive_letter();
    let mut sys_drives = Vec::new();
    let mut fixed_drives = Vec::new();
    let mut removable_drives = Vec::new();

    for bit in 2..26u32 {
        if (mask & (1 << bit)) == 0 {
            continue;
        }
        let letter = (b'A' + bit as u8) as char;
        let root_str = format!("{letter}:\\");
        let root = WidePath::from_str_lossless(&root_str);
        let root_z = root.to_wide_z();
        let dtype = unsafe { GetDriveTypeW(PCWSTR(root_z.as_ptr())) };
        if sys_letter == Some(letter) && dtype == DRIVE_FIXED {
            sys_drives.push(root);
        } else if dtype == DRIVE_FIXED {
            fixed_drives.push(root);
        } else if dtype == DRIVE_REMOVABLE {
            removable_drives.push(root);
        }
    }

    sys_drives.extend(fixed_drives);
    sys_drives.extend(removable_drives);
    sys_drives
}

/// Return `<drive>:\$Recycle.Bin\<SID>` paths for the current user across candidate drives.
pub fn recycle_bin_user_dirs() -> Option<Vec<WidePath>> {
    let sid = current_user_sid_string()?;
    let rb_name: Vec<u16> = "$Recycle.Bin".encode_utf16().collect();
    let sid_u16: Vec<u16> = sid.encode_utf16().collect();
    Some(
        recycle_bin_candidate_drives()
            .into_iter()
            .map(|drive_root| drive_root.join_child(&rb_name).join_child(&sid_u16))
            .collect(),
    )
}

/// Read the original item display name from a Recycle Bin `$I` metadata file.
pub fn read_recycle_original_name(i_path: &WidePath) -> Option<String> {
    let bytes = read_small_file_wide(i_path)?;
    let parsed = parse_recycle_i_file(&bytes)?;
    let name = parsed.original_path.display_name();
    if name.is_empty() { None } else { Some(name) }
}

fn read_small_file_wide(path: &WidePath) -> Option<Vec<u8>> {
    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    let wide = path.to_extended_wide_z();
    let h = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_SEQUENTIAL_SCAN,
            None,
        )
    }
    .ok()?;
    let _guard = HandleGuard(h);

    let mut out = Vec::with_capacity(640);
    let mut buf = [0u8; 4096];
    loop {
        let mut read = 0u32;
        if unsafe { ReadFile(h, Some(&mut buf), Some(&mut read), None) }.is_err() {
            return None;
        }
        if read == 0 {
            break;
        }
        if out.len() + read as usize > 64 * 1024 {
            return None;
        }
        out.extend_from_slice(&buf[..read as usize]);
    }
    Some(out)
}

fn lowercase_u16_key(units: &[u16]) -> Vec<u16> {
    units
        .iter()
        .map(|&u| {
            if u < 128 {
                (u as u8 as char).to_ascii_lowercase() as u16
            } else {
                u
            }
        })
        .collect()
}

fn find_data_file_name(data: &WIN32_FIND_DATAW) -> &[u16] {
    let len = data
        .cFileName
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(data.cFileName.len());
    &data.cFileName[..len]
}

const RECYCLE_FIRST_BATCH_MAX: usize = 64;
const RECYCLE_FIRST_BATCH_US: u64 = 16_000;
const RECYCLE_STREAM_BATCH_MAX: usize = 512;

fn enumerate_single_recycle_dir_streaming<F>(
    rb_dir: &WidePath,
    cancel: &Arc<AtomicBool>,
    first_batch: &mut bool,
    total_emitted: &mut usize,
    on_batch: &mut F,
) -> bool
where
    F: FnMut(RawBatch) -> bool,
{
    struct FindGuard(HANDLE);
    impl Drop for FindGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = FindClose(self.0);
            }
        }
    }

    if cancel.load(Ordering::Acquire) {
        return false;
    }

    let mut pattern = rb_dir.to_extended_wide_z();
    pattern.pop();
    if pattern.last() != Some(&(b'\\' as u16)) {
        pattern.push(b'\\' as u16);
    }
    pattern.push(b'*' as u16);
    pattern.push(0);

    let mut data = WIN32_FIND_DATAW::default();
    let Ok(handle) = (unsafe {
        FindFirstFileExW(
            PCWSTR(pattern.as_ptr()),
            FindExInfoBasic,
            &mut data as *mut _ as *mut _,
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    }) else {
        return true;
    };
    let _find_guard = FindGuard(handle);

    let mut r_map: HashMap<Vec<u16>, (Vec<u16>, bool, u64)> = HashMap::new();
    let mut i_list: Vec<(Vec<u16>, Vec<u16>)> = Vec::new();
    let dollar = b'$' as u16;
    let i_lo = b'i' as u16;
    let i_hi = b'I' as u16;
    let r_lo = b'r' as u16;
    let r_hi = b'R' as u16;

    loop {
        if cancel.load(Ordering::Acquire) {
            return false;
        }
        let name = find_data_file_name(&data);
        if name.len() >= 3 && name[0] == dollar {
            let prefix = name[1];
            if prefix == i_lo || prefix == i_hi {
                i_list.push((lowercase_u16_key(&name[2..]), name.to_vec()));
            } else if prefix == r_lo || prefix == r_hi {
                let is_dir = (data.dwFileAttributes & FILE_ATTR_DIRECTORY) != 0;
                let size = if is_dir {
                    0
                } else {
                    ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64)
                };
                r_map.insert(lowercase_u16_key(&name[2..]), (name.to_vec(), is_dir, size));
            }
        }
        if unsafe { FindNextFileW(handle, &mut data) }.is_err() {
            break;
        }
    }

    if i_list.is_empty() || r_map.is_empty() {
        return true;
    }

    let mut batch_limit = if *first_batch {
        RECYCLE_FIRST_BATCH_MAX
    } else {
        RECYCLE_STREAM_BATCH_MAX
    };
    let mut batch = RawBatch {
        name_arena: Vec::with_capacity(batch_limit * 24),
        entries: Vec::with_capacity(batch_limit),
        created_ft: Vec::new(),
        accessed_ft: Vec::new(),
        recycle_meta: Some(Vec::with_capacity(batch_limit)),
    };
    let mut first_entry_qpc: Option<u64> = None;

    for (key, i_name) in i_list {
        if cancel.load(Ordering::Acquire) {
            return false;
        }
        let Some((r_exact, is_dir, r_size)) = r_map.get(&key) else {
            continue;
        };
        let i_path = rb_dir.join_child(&i_name);
        let Some(bytes) = read_small_file_wide(&i_path) else {
            continue;
        };
        let Some(parsed) = parse_recycle_i_file(&bytes) else {
            continue;
        };
        let fname = parsed.original_path.file_name_u16();
        if fname.is_empty() {
            continue;
        }
        let (Ok(off), Ok(len)) = (
            u32::try_from(batch.name_arena.len()),
            u16::try_from(fname.len()),
        ) else {
            continue;
        };

        if first_entry_qpc.is_none() {
            first_entry_qpc = Some(qpc_now());
        }
        let is_dir = *is_dir;
        let size = if is_dir {
            0
        } else if parsed.file_size > 0 {
            parsed.file_size
        } else {
            *r_size
        };
        let original_dir = parsed
            .original_path
            .parent()
            .unwrap_or_else(|| WidePath::from_str_lossless(""));

        batch.name_arena.extend_from_slice(fname);
        batch.entries.push(EntryRecord {
            name_offset: off,
            name_len: len,
            ext_offset: compute_ext_offset(fname, is_dir),
            attrs: if is_dir { FILE_ATTR_DIRECTORY } else { 0x20 },
            reparse_tag: 0,
            size,
            modified_ft: parsed.deleted_ft,
        });
        if let Some(ref mut meta) = batch.recycle_meta {
            meta.push(RecycleItemMeta {
                recycle_path: rb_dir.join_child(r_exact),
                original_dir,
            });
        }
        *total_emitted += 1;

        let time_flush = *first_batch
            && first_entry_qpc.is_some_and(|t0| {
                ticks_to_us(qpc_now().saturating_sub(t0)) >= RECYCLE_FIRST_BATCH_US
            });
        if batch.entries.len() >= batch_limit || time_flush {
            let next_cap = if *total_emitted >= 2048 {
                2048
            } else {
                RECYCLE_STREAM_BATCH_MAX
            };
            let to_send = std::mem::replace(
                &mut batch,
                RawBatch {
                    name_arena: Vec::with_capacity(next_cap * 24),
                    entries: Vec::with_capacity(next_cap),
                    created_ft: Vec::new(),
                    accessed_ft: Vec::new(),
                    recycle_meta: Some(Vec::with_capacity(next_cap)),
                },
            );
            if !on_batch(to_send) {
                return false;
            }
            *first_batch = false;
            batch_limit = next_cap;
        }
    }

    if !batch.entries.is_empty() {
        *first_batch = false;
        if !on_batch(batch) {
            return false;
        }
    }

    true
}

fn enumerate_recycle_bin_shell_batch(cancel: &Arc<AtomicBool>) -> Result<RawBatch, String> {
    if cancel.load(Ordering::Acquire) {
        return Ok(RawBatch {
            name_arena: Vec::new(),
            entries: Vec::new(),
            created_ft: Vec::new(),
            accessed_ft: Vec::new(),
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
            created_ft: Vec::new(),
            accessed_ft: Vec::new(),
            recycle_meta: Some(Vec::new()),
        });
    };

    let mut batch = RawBatch {
        name_arena: Vec::new(),
        entries: Vec::new(),
        created_ft: Vec::new(),
        accessed_ft: Vec::new(),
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

pub fn enumerate_recycle_bin_streaming<F>(
    cancel: &Arc<AtomicBool>,
    mut on_batch: F,
) -> Result<usize, String>
where
    F: FnMut(RawBatch) -> bool,
{
    if cancel.load(Ordering::Acquire) {
        return Ok(0);
    }
    if let Some(rb_dirs) = recycle_bin_user_dirs() {
        let mut total = 0usize;
        let mut first_batch = true;
        for rb_dir in rb_dirs {
            if !enumerate_single_recycle_dir_streaming(
                &rb_dir,
                cancel,
                &mut first_batch,
                &mut total,
                &mut on_batch,
            ) {
                break;
            }
        }
        return Ok(total);
    }

    let batch = enumerate_recycle_bin_shell_batch(cancel)?;
    let total = batch.entries.len();
    if total > 0 {
        let _ = on_batch(batch);
    }
    Ok(total)
}

pub fn enumerate_recycle_bin_batch(cancel: &Arc<AtomicBool>) -> Result<RawBatch, String> {
    let mut combined = RawBatch {
        name_arena: Vec::new(),
        entries: Vec::new(),
        created_ft: Vec::new(),
        accessed_ft: Vec::new(),
        recycle_meta: Some(Vec::new()),
    };
    enumerate_recycle_bin_streaming(cancel, |batch| {
        let base_off = combined.name_arena.len() as u32;
        combined.name_arena.extend_from_slice(&batch.name_arena);
        for mut rec in batch.entries {
            rec.name_offset += base_off;
            combined.entries.push(rec);
        }
        if let (Some(dst), Some(src)) = (&mut combined.recycle_meta, batch.recycle_meta) {
            dst.extend(src);
        }
        true
    })?;
    Ok(combined)
}

fn try_parse_recycle_child_pidl(folder: &IShellFolder, target: &WidePath) -> Option<OwnedPidl> {
    let clean = strip_extended_prefix_string(target);
    let clean_z: Vec<u16> = clean.encode_utf16().chain(Some(0)).collect();
    let mut pidl_raw: *mut ITEMIDLIST = std::ptr::null_mut();
    let hr = unsafe {
        folder.ParseDisplayName(
            HWND::default(),
            None,
            PCWSTR(clean_z.as_ptr()),
            None,
            &mut pidl_raw,
            std::ptr::null_mut(),
        )
    };
    if hr.is_ok() && !pidl_raw.is_null() {
        Some(OwnedPidl(pidl_raw))
    } else {
        None
    }
}

fn collect_matching_recycle_pidls(
    folder: &IShellFolder,
    targets: &[WidePath],
) -> Result<Vec<(WidePath, OwnedPidl)>, String> {
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    let mut matched = Vec::with_capacity(targets.len());
    let mut remaining: HashSet<String> = HashSet::new();
    for t in targets {
        let key = strip_extended_prefix_string(t).to_ascii_lowercase();
        if let Some(pidl) = try_parse_recycle_child_pidl(folder, t) {
            matched.push((t.clone(), pidl));
        } else {
            remaining.insert(key);
        }
    }
    if remaining.is_empty() {
        return Ok(matched);
    }

    let mut enum_id: Option<IEnumIDList> = None;
    let flags = (SHCONTF_FOLDERS.0 | SHCONTF_NONFOLDERS.0 | SHCONTF_INCLUDEHIDDEN.0) as u32;
    let hr = unsafe { folder.EnumObjects(HWND::default(), flags, &mut enum_id) };
    if hr.is_err() {
        return Err(format!("Failed to enumerate Recycle Bin: {}", hr.message()));
    }
    let Some(enum_id) = enum_id else {
        return Ok(matched);
    };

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
        if remaining.remove(&key) {
            matched.push((rp, guard));
            if remaining.is_empty() {
                break;
            }
        }
    }
    Ok(matched)
}

fn path_exists_on_disk(path: &WidePath) -> bool {
    let ext = path.to_extended_wide_z();
    let attrs = unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) };
    attrs != INVALID_FILE_ATTRS
}

/// The item is not in the Recycle Bin any more, so it can never be restored.
pub const ITEM_NOT_IN_BIN: ItemStatus = ItemStatus::Failed(ERROR_NOT_FOUND.0 as i32);

/// The status of an item that the shell does not list in the Recycle Bin.
fn not_found_in_bin(path: &WidePath) -> ItemStatus {
    match query_file_identity(path) {
        Err(e)
            if e.code() == ERROR_FILE_NOT_FOUND.to_hresult()
                || e.code() == ERROR_PATH_NOT_FOUND.to_hresult() =>
        {
            ITEM_NOT_IN_BIN
        }
        _ => ItemStatus::Failed(-1),
    }
}

/// The outcomes of items without a readable bin record. A search that was cancelled proves nothing.
fn unresolved_outcomes<'a>(
    paths: impl Iterator<Item = &'a WidePath>,
    is_cancelled: bool,
) -> Vec<ItemOutcome> {
    paths
        .map(|p| ItemOutcome {
            source: p.to_string_lossy(),
            destination: None,
            status: match is_cancelled {
                true => ItemStatus::Failed(-1),
                false => not_found_in_bin(p),
            },
        })
        .collect()
}

pub fn restore_recycle_items_sta(
    input_paths: &[WidePath],
    owner: HWND,
    cancel: &Arc<AtomicBool>,
) -> (Vec<ItemOutcome>, Vec<WidePath>, Option<String>) {
    let _com = ComStaGuard::enter();
    if cancel.load(Ordering::Acquire) {
        let outcomes = input_paths
            .iter()
            .map(|p| ItemOutcome {
                source: p.to_string_lossy(),
                destination: None,
                status: ItemStatus::Cancelled,
            })
            .collect();
        return (outcomes, Vec::new(), None);
    }

    // Resolve any original paths (from Undo fallback when `$R...` path wasn't captured)
    // on this STA thread rather than ever enumerating the Recycle Bin on the UI thread.
    let mut recycle_paths: Vec<WidePath> = Vec::with_capacity(input_paths.len());
    let mut unresolved_originals: Vec<(&WidePath, String)> = Vec::new();
    let mut gone: Vec<ItemOutcome> = Vec::new();
    for p in input_paths {
        if read_companion_i_meta(p).is_some() {
            recycle_paths.push(p.clone());
        } else {
            unresolved_originals.push((p, strip_extended_prefix_string(p).to_ascii_lowercase()));
        }
    }
    if !unresolved_originals.is_empty() {
        match enumerate_recycle_bin_batch(cancel) {
            Ok(batch) => {
                if let Some(ref meta) = batch.recycle_meta {
                    // Build a single O(N) map of original path -> most recently deleted recycle path.
                    let mut latest_by_orig: std::collections::HashMap<String, (u64, WidePath)> =
                        std::collections::HashMap::with_capacity(meta.len());
                    for (i, m) in meta.iter().enumerate() {
                        let e = &batch.entries[i];
                        let name_slice = &batch.name_arena[e.name_offset as usize
                            ..(e.name_offset as usize + e.name_len as usize)];
                        let reconstructed = m.original_dir.join_child(name_slice);
                        let key = strip_extended_prefix_string(&reconstructed).to_ascii_lowercase();
                        let ts = e.modified_ft;
                        latest_by_orig
                            .entry(key)
                            .and_modify(|(b_ts, b_rp)| {
                                if ts >= *b_ts {
                                    *b_ts = ts;
                                    *b_rp = m.recycle_path.clone();
                                }
                            })
                            .or_insert_with(|| (ts, m.recycle_path.clone()));
                    }
                    unresolved_originals.retain(|(_, want_orig)| {
                        let found = latest_by_orig.get(want_orig);
                        recycle_paths.extend(found.map(|(_, rp)| rp.clone()));
                        found.is_none()
                    });
                }
                let not_found = unresolved_originals.iter().map(|(p, _)| *p);
                gone = unresolved_outcomes(not_found, cancel.load(Ordering::Acquire));
            }
            Err(msg) => {
                let outcomes = input_paths
                    .iter()
                    .map(|p| ItemOutcome {
                        source: p.to_string_lossy(),
                        destination: None,
                        status: ItemStatus::Failed(-1),
                    })
                    .collect();
                return (outcomes, Vec::new(), Some(msg));
            }
        }
    }
    if recycle_paths.is_empty() {
        let outcomes = input_paths
            .iter()
            .map(|p| ItemOutcome {
                source: p.to_string_lossy(),
                destination: None,
                status: match cancel.load(Ordering::Acquire) {
                    true => ItemStatus::Failed(-1),
                    false => ITEM_NOT_IN_BIN,
                },
            })
            .collect();
        return (
            outcomes,
            Vec::new(),
            Some("Deleted item(s) could not be found in the Recycle Bin.".to_string()),
        );
    }
    let recycle_paths = recycle_paths.as_slice();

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
                .chain(gone)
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
                .chain(gone)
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
                status: not_found_in_bin(p),
            })
            .chain(gone)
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
            not_found_in_bin(rp)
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

    outcomes.extend(gone);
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

/// Notify the Windows Shell that the Recycle Bin contents/icon state changed.
pub fn notify_recycle_bin_changed() {
    let _com = ComStaGuard::enter();
    let Ok(pidl_rb) = (unsafe { SHGetKnownFolderIDList(&FOLDERID_RecycleBinFolder, 0, None) })
    else {
        return;
    };
    let _pidl_guard = OwnedPidl(pidl_rb);
    unsafe {
        SHChangeNotify(
            SHCNE_UPDATEDIR,
            SHCNF_IDLIST,
            Some(pidl_rb as *const _),
            None,
        );
        SHChangeNotify(
            SHCNE_UPDATEITEM,
            SHCNF_IDLIST,
            Some(pidl_rb as *const _),
            None,
        );
    }
}

fn invoke_recycle_item_properties_on_pidls(
    folder: &IShellFolder,
    owner: HWND,
    pidl_ptrs: &[*const ITEMIDLIST],
) -> Result<(), String> {
    let invoke_res: windows::core::Result<()> = (|| unsafe {
        let ctx: IContextMenu = folder.GetUIObjectOf(owner, pidl_ptrs, None)?;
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
                lpVerb: PCSTR(s!("properties").as_ptr()),
                lpVerbW: w!("properties"),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            ctx.InvokeCommand(&ici as *const _ as *const _)
        };
        let _ = DestroyMenu(hmenu);
        res
    })();
    invoke_res.map_err(|e| {
        format!(
            "Failed to open Recycle Bin item properties: {}",
            e.message()
        )
    })
}

/// Fast O(1) direct properties invocation via `IShellFolder::ParseDisplayName`.
/// Never enumerates the Recycle Bin; returns `Err` if direct binding is unsupported.
pub fn try_open_recycle_item_properties_direct(
    owner: HWND,
    meta: &RecycleItemMeta,
) -> Result<(), String> {
    let _com = ComStaGuard::enter();
    let folder = bind_recycle_bin_folder()?;
    let pidl = try_parse_recycle_child_pidl(&folder, &meta.recycle_path)
        .ok_or_else(|| "Direct Recycle Bin PIDL lookup unavailable.".to_string())?;
    let pidl_ptr = pidl.0 as *const ITEMIDLIST;
    invoke_recycle_item_properties_on_pidls(&folder, owner, &[pidl_ptr])
}

pub fn open_recycle_item_properties_sta(owner: HWND, meta: &RecycleItemMeta) -> Result<(), String> {
    let _com = ComStaGuard::enter();
    let folder = bind_recycle_bin_folder()?;
    let matched =
        collect_matching_recycle_pidls(&folder, std::slice::from_ref(&meta.recycle_path))?;
    if matched.is_empty() {
        return Err("Selected item could not be found in the Recycle Bin.".to_string());
    }
    let pidl_ptrs: Vec<*const ITEMIDLIST> = matched.iter().map(|(_, p)| p.0 as *const _).collect();
    invoke_recycle_item_properties_on_pidls(&folder, owner, &pidl_ptrs)
}

pub fn open_recycle_bin_properties(owner: HWND) -> Result<(), String> {
    let _com = ComStaGuard::enter();
    let pidl_rb = unsafe { SHGetKnownFolderIDList(&FOLDERID_RecycleBinFolder, 0, None) }
        .map_err(|e| format!("Failed to locate Recycle Bin: {}", e.message()))?;
    let _pidl_guard = OwnedPidl(pidl_rb);
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        hwnd: owner,
        lpVerb: w!("properties"),
        lpIDList: pidl_rb as *mut _,
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut sei) }
        .map_err(|e| format!("Failed to open Recycle Bin properties: {}", e.message()))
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
    fn bl067_an_unlisted_item_is_only_given_up_when_it_is_gone() {
        let dir = std::env::temp_dir().join(format!("lc-bl067-bin-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let there = not_found_in_bin(&WidePath::from_os_str(dir.as_os_str()));
        let gone = not_found_in_bin(&WidePath::from_os_str(dir.join("$R1.txt").as_os_str()));
        std::fs::remove_dir(&dir).unwrap();
        assert_eq!((there, gone), (ItemStatus::Failed(-1), ITEM_NOT_IN_BIN));
    }

    #[test]
    fn bl080_every_item_without_a_bin_record_gets_an_outcome() {
        let dir = std::env::temp_dir().join(format!("lc-bl080-bin-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let there = WidePath::from_os_str(dir.as_os_str());
        let gone = WidePath::from_os_str(dir.join("$R1.txt").as_os_str());
        let of = |is_cancelled| -> Vec<_> {
            unresolved_outcomes([&there, &gone].into_iter(), is_cancelled)
                .into_iter()
                .map(|o| (o.source, o.status))
                .collect()
        };
        let (searched, cancelled) = (of(false), of(true));
        std::fs::remove_dir(&dir).unwrap();
        let unknown = ItemStatus::Failed(-1);
        let [there, gone] = [there, gone].map(|p| p.to_string_lossy());
        let want = [(there.clone(), unknown), (gone.clone(), ITEM_NOT_IN_BIN)];
        assert_eq!(searched, want);
        assert_eq!(cancelled, [(there, unknown), (gone, unknown)]);
    }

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
    fn formats_sid_and_streams_direct_recycle_dir_pairs() {
        assert_eq!(
            format_sid_parts([0, 0, 0, 0, 0, 5], &[21, 100, 200, 300, 1001]),
            "S-1-5-21-100-200-300-1001"
        );
        let sid = current_user_sid_string().expect("current user sid");
        assert!(sid.starts_with("S-1-"), "unexpected sid: {sid}");

        let root = std::env::temp_dir().join(format!(
            "lc-rb-direct-stream-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let make_v2 = |orig: &str, size: u64, ft: u64| -> Vec<u8> {
            let orig_u16: Vec<u16> = orig.encode_utf16().chain(Some(0)).collect();
            let mut v2 = Vec::new();
            v2.extend_from_slice(&2u64.to_le_bytes());
            v2.extend_from_slice(&size.to_le_bytes());
            v2.extend_from_slice(&ft.to_le_bytes());
            v2.extend_from_slice(&(orig_u16.len() as u32).to_le_bytes());
            for u in &orig_u16 {
                v2.extend_from_slice(&u.to_le_bytes());
            }
            v2
        };

        std::fs::write(
            root.join("$IAAA111.txt"),
            make_v2(r"C:\Temp\notes.txt", 123, 999),
        )
        .unwrap();
        std::fs::write(root.join("$RAAA111.txt"), b"hello").unwrap();

        std::fs::write(root.join("$IBBB222"), make_v2(r"C:\Temp\MyFolder", 0, 888)).unwrap();
        std::fs::create_dir_all(root.join("$RBBB222")).unwrap();

        // Orphaned $I without matching $R must be skipped.
        std::fs::write(
            root.join("$IORPHAN.log"),
            make_v2(r"C:\Temp\ghost.log", 50, 777),
        )
        .unwrap();

        let rb_wp = WidePath::from_os_str(root.as_os_str());
        let cancel = Arc::new(AtomicBool::new(false));
        let mut first_batch = true;
        let mut total = 0usize;
        let mut names = Vec::new();
        let mut is_dirs = Vec::new();
        let mut recycle_paths = Vec::new();
        let cont = enumerate_single_recycle_dir_streaming(
            &rb_wp,
            &cancel,
            &mut first_batch,
            &mut total,
            &mut |batch| {
                let meta = batch.recycle_meta.as_ref().unwrap();
                for (i, rec) in batch.entries.iter().enumerate() {
                    let s = rec.name_offset as usize;
                    let e = s + rec.name_len as usize;
                    names.push(String::from_utf16_lossy(&batch.name_arena[s..e]));
                    is_dirs.push(rec.is_dir());
                    recycle_paths.push(meta[i].recycle_path.to_string_lossy());
                }
                true
            },
        );
        assert!(cont);
        assert_eq!(total, 2);
        assert_eq!(names.len(), 2);
        assert!(names.contains(&"notes.txt".to_string()));
        assert!(names.contains(&"MyFolder".to_string()));
        let folder_idx = names.iter().position(|n| n == "MyFolder").unwrap();
        assert!(is_dirs[folder_idx]);
        assert!(recycle_paths[folder_idx].ends_with("$RBBB222"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn live_recycle_enumerate_restore_and_delete_round_trip() {
        use crate::shell::ops_sta::{OpsStaHost, OwnBinItems, WriteVerb};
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
            // Only ends a hang: the shell can be slow on a busy machine.
            let deadline = Instant::now() + Duration::from_secs(60);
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
        // Restoring or deleting through the app leaves the `$I` records behind.
        let _bin_items = OwnBinItems::new(&rec_res);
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
