use crate::fs::drives::{DRIVE_FIXED, is_likely_local_fixed};
use crate::model::entry::is_name_surrogate_reparse;
use crate::model::location::WidePath;
use std::collections::HashSet;
use std::os::windows::process::CommandExt;
use std::sync::Once;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_CANCELLED, ERROR_DIR_NOT_EMPTY, ERROR_FILE_EXISTS,
    ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, FreeLibrary, HANDLE, HINSTANCE, HMODULE, HWND,
    LPARAM, LRESULT, POINT, S_OK, WIN32_ERROR, WPARAM,
};
#[cfg(test)]
use windows::Win32::Foundation::{ERROR_NO_MORE_FILES, GetLastError};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CREATE_NEW, CreateDirectoryW, CreateFileW,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_NONE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FileAttributeTagInfo, FindClose, FindFirstFileW, GetDiskFreeSpaceExW, GetDriveTypeW,
    GetFileAttributesW, GetFileInformationByHandle, GetFileInformationByHandleEx,
    GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, INVALID_FILE_ATTRIBUTES, MoveFileExW,
    OPEN_EXISTING, RemoveDirectoryW, WIN32_FIND_DATAW,
};
#[cfg(test)]
use windows::Win32::Storage::FileSystem::{
    DeleteFileW, FILE_ATTRIBUTE_READONLY, FindNextFileW, SetFileAttributesW,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize, IDataObject, IPersistFile, STGM_READ,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_DWORD, REG_VALUE_TYPE,
    RRF_RT_REG_DWORD, RegCloseKey, RegGetValueW, RegOpenKeyExW,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, CMF_EXPLORE, CMF_NORMAL, CMINVOKECOMMANDINFOEX, IContextMenu, IContextMenu2,
    IContextMenu3, ILFree, IShellFolder, IShellLinkW, SEE_MASK_FLAG_NO_UI, SEE_MASK_INVOKEIDLIST,
    SEE_MASK_UNICODE, SHBindToParent, SHCreateShellItemArrayFromIDLists, SHELLEXECUTEINFOW,
    SHGetPathFromIDListW, SHMultiFileProperties, SHParseDisplayName, ShellExecuteExW,
    ShellExecuteW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow, GWLP_USERDATA,
    GetWindowLongPtrW, RegisterClassExW, SW_SHOWNORMAL, SetForegroundWindow, SetWindowLongPtrW,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx, WM_DRAWITEM, WM_INITMENUPOPUP,
    WM_MEASUREITEM, WM_MENUCHAR, WNDCLASSEXW, WS_POPUP,
};
use windows::core::{HRESULT, Interface, PCSTR, PCWSTR, s};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileIdentity {
    pub volume_serial: u32,
    pub index_high: u32,
    pub index_low: u32,
}

const RESERVED_DOS_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

pub fn validate_entry_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        return Err("Name cannot be empty.");
    }
    if name == "." || name == ".." {
        return Err("Name cannot be '.' or '..'.");
    }
    if name.ends_with(' ') || name.ends_with('.') {
        return Err("Name cannot end with a space or a period.");
    }
    for ch in name.chars() {
        if (ch as u32) < 32 || matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            return Err("Name contains invalid Windows filename characters.");
        }
    }
    let stem = name.split('.').next().unwrap_or(name);
    if RESERVED_DOS_NAMES
        .iter()
        .any(|r| r.eq_ignore_ascii_case(stem))
    {
        return Err("Name is a reserved Windows device name.");
    }
    Ok(())
}

/// UTF-16 selection range for inline rename: stem for ordinary files, whole name for folders and lone dotfiles.
pub fn rename_stem_selection(name: &str, is_dir: bool) -> (usize, usize) {
    let full_len = name.encode_utf16().count();
    if is_dir {
        return (0, full_len);
    }
    if let Some(dot_byte) = name.rfind('.')
        && dot_byte > 0
        && dot_byte + 1 < name.len()
    {
        let stem_u16 = name[..dot_byte].encode_utf16().count();
        return (0, stem_u16);
    }
    (0, full_len)
}

pub fn extension_changed(old_name: &str, new_name: &str, is_dir: bool) -> bool {
    if is_dir {
        return false;
    }
    fn ext_slice(s: &str) -> &str {
        match s.rfind('.') {
            Some(i) if i > 0 && i + 1 < s.len() => &s[i + 1..],
            _ => "",
        }
    }
    !ext_slice(old_name).eq_ignore_ascii_case(ext_slice(new_name))
}

pub fn suggest_unique_folder_name(dir: &WidePath) -> String {
    let base = "New folder";
    let base_u16: Vec<u16> = base.encode_utf16().collect();
    if !path_exists_no_follow(&dir.join_child(&base_u16)) {
        return base.to_string();
    }
    for n in 2..10_000 {
        let candidate = format!("{base} ({n})");
        let cand_u16: Vec<u16> = candidate.encode_utf16().collect();
        if !path_exists_no_follow(&dir.join_child(&cand_u16)) {
            return candidate;
        }
    }
    format!("{base} ({})", std::process::id())
}

pub fn path_exists_no_follow(path: &WidePath) -> bool {
    let ext = path.to_extended_wide_z();
    let attrs = unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) };
    attrs != INVALID_FILE_ATTRIBUTES
}

/// Attributes, identity, size and times of `path` itself (links are not followed), plus its reparse
/// tag (0 when it is not a reparse point). All values come from one handle.
fn query_file_info(path: &WidePath) -> windows::core::Result<(BY_HANDLE_FILE_INFORMATION, u32)> {
    let ext = path.to_extended_wide_z();
    unsafe {
        let h: HANDLE = CreateFileW(
            PCWSTR(ext.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        let mut res = GetFileInformationByHandle(h, &mut info);
        let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
        if res.is_ok() && (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
            res = GetFileInformationByHandleEx(
                h,
                FileAttributeTagInfo,
                &mut tag as *mut _ as *mut _,
                std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
            );
        }
        let _ = CloseHandle(h);
        res?;
        Ok((info, tag.ReparseTag))
    }
}

fn identity_from_info(info: &BY_HANDLE_FILE_INFORMATION) -> FileIdentity {
    FileIdentity {
        volume_serial: info.dwVolumeSerialNumber,
        index_high: info.nFileIndexHigh,
        index_low: info.nFileIndexLow,
    }
}

/// What the file code did to items, for tests that prove that a refused step did nothing.
#[cfg(test)]
pub static ACTION_LOG: std::sync::Mutex<Vec<(&str, WidePath)>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
pub fn log_action(what: &'static str, path: &WidePath) {
    let mut log = ACTION_LOG.lock().unwrap_or_else(|e| e.into_inner());
    log.push((what, path.clone()));
}

pub fn query_file_identity(path: &WidePath) -> windows::core::Result<FileIdentity> {
    query_file_info(path).map(|(info, _)| identity_from_info(&info))
}

pub fn capture_file_identity(path: &WidePath) -> Option<FileIdentity> {
    query_file_identity(path).ok()
}

/// Identity, size and last-write time of a file, used to tell whether it was edited since.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub identity: FileIdentity,
    pub size: u64,
    pub last_write: u64,
}

pub fn stamp_from_info(info: &BY_HANDLE_FILE_INFORMATION) -> FileStamp {
    let join = |high: u32, low: u32| (u64::from(high) << 32) | u64::from(low);
    FileStamp {
        identity: identity_from_info(info),
        size: join(info.nFileSizeHigh, info.nFileSizeLow),
        last_write: join(
            info.ftLastWriteTime.dwHighDateTime,
            info.ftLastWriteTime.dwLowDateTime,
        ),
    }
}

fn query_file_stamp(path: &WidePath) -> windows::core::Result<FileStamp> {
    let (info, _) = query_file_info(path)?;
    Ok(stamp_from_info(&info))
}

pub fn capture_file_stamp(path: &WidePath) -> Option<FileStamp> {
    query_file_stamp(path).ok()
}

/// Why an undo or redo step was not carried out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoRefusal {
    pub message: String,
    /// Trying again cannot succeed, so the step should leave the history instead of blocking it.
    pub permanent: bool,
}

impl UndoRefusal {
    pub fn permanent(message: String) -> Self {
        Self {
            message,
            permanent: true,
        }
    }

    pub fn temporary(message: String) -> Self {
        Self {
            message,
            permanent: false,
        }
    }

    /// A Windows error on `path`. Only a missing item is permanent; sharing and access errors pass.
    fn from_error(path: &WidePath, e: &windows::core::Error) -> Self {
        let code = e.code();
        Self {
            message: format!(
                "Could not remove '{}': {}",
                path.display_name(),
                format_win32_error(code.0 as u32)
            ),
            permanent: code == ERROR_FILE_NOT_FOUND.to_hresult()
                || code == ERROR_PATH_NOT_FOUND.to_hresult(),
        }
    }
}

/// Check that a file LightCommander created is still the same file and unedited.
pub fn check_created_file_unchanged(
    path: &WidePath,
    expected: Option<FileStamp>,
) -> Result<(), UndoRefusal> {
    let current = query_file_stamp(path).map_err(|e| UndoRefusal::from_error(path, &e))?;
    if Some(current) != expected {
        return Err(UndoRefusal::permanent(format!(
            "'{}' was not removed because it was changed since it was created.",
            path.display_name()
        )));
    }
    Ok(())
}

/// Remove a folder that LightCommander created, only while it is still that same folder and empty.
/// `RemoveDirectoryW` refuses a folder with any contents, so nothing the user added can be lost.
pub fn remove_created_folder(
    path: &WidePath,
    expected: Option<FileIdentity>,
) -> Result<(), UndoRefusal> {
    let name = path.display_name();
    let (info, tag) = query_file_info(path).map_err(|e| UndoRefusal::from_error(path, &e))?;
    // A folder can become a junction or mount point in place and keep its identity. Removing it
    // would then drop the link although its target has contents.
    let is_created_folder = Some(identity_from_info(&info)) == expected
        && (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0
        && !is_name_surrogate_reparse(tag);
    if !is_created_folder {
        return Err(UndoRefusal::permanent(format!(
            "'{name}' was not removed because it was replaced since it was created."
        )));
    }
    let ext = path.to_extended_wide_z();
    unsafe { RemoveDirectoryW(PCWSTR(ext.as_ptr())) }.map_err(|e| {
        if e.code() == ERROR_DIR_NOT_EMPTY.to_hresult() {
            UndoRefusal::permanent(format!(
                "'{name}' was not removed because it is no longer empty."
            ))
        } else {
            UndoRefusal::from_error(path, &e)
        }
    })?;
    #[cfg(test)]
    log_action("remove folder", path);
    Ok(())
}

pub fn create_new_folder(dir: &WidePath, name: &str) -> Result<WidePath, String> {
    validate_entry_name(name).map_err(|e| e.to_string())?;
    let name_u16: Vec<u16> = name.encode_utf16().collect();
    let full = dir.join_child(&name_u16);
    if path_exists_no_follow(&full) {
        return Err("An item with that name already exists.".to_string());
    }
    let ext = full.to_extended_wide_z();
    let res = unsafe { CreateDirectoryW(PCWSTR(ext.as_ptr()), None) };
    match res {
        Ok(()) => Ok(full),
        Err(e) => {
            let code = WIN32_ERROR::from_error(&e).unwrap_or(WIN32_ERROR(e.code().0 as u32));
            if code == ERROR_ALREADY_EXISTS {
                Err("An item with that name already exists.".to_string())
            } else {
                Err(format!("Could not create folder: {}", e.message()))
            }
        }
    }
}

pub fn rename_item_safe(
    dir: &WidePath,
    old_name_u16: &[u16],
    new_name: &str,
    expected_id: Option<FileIdentity>,
) -> Result<WidePath, String> {
    validate_entry_name(new_name).map_err(|e| e.to_string())?;
    let old_path = dir.join_child(old_name_u16);
    let new_u16: Vec<u16> = new_name.encode_utf16().collect();
    let new_path = dir.join_child(&new_u16);

    if old_name_u16 == new_u16.as_slice() {
        return Ok(old_path);
    }

    // Recheck source identity immediately before rename (SPEC §4)
    let current_id = capture_file_identity(&old_path)
        .ok_or_else(|| "The source item is no longer available. Please refresh.".to_string())?;
    if let Some(exp) = expected_id
        && current_id != exp
    {
        return Err(
            "The source item was replaced after selection. Refresh before renaming.".to_string(),
        );
    }

    let old_str = String::from_utf16_lossy(old_name_u16);
    let is_case_only = old_str != new_name && old_str.to_lowercase() == new_name.to_lowercase();

    if path_exists_no_follow(&new_path) {
        if is_case_only {
            // Confirm it resolves to the exact same file ID (not a distinct case-sensitive sibling!)
            if let Some(target_id) = capture_file_identity(&new_path)
                && target_id != current_id
            {
                return Err("A distinct item with that name already exists.".to_string());
            }
        } else {
            return Err("An item with that name already exists. Choose another name.".to_string());
        }
    }

    let old_ext = old_path.to_extended_wide_z();
    let new_ext = new_path.to_extended_wide_z();
    #[cfg(test)]
    log_action("rename", &old_path);
    // MoveFileExW without MOVEFILE_REPLACE_EXISTING: never overwrites!
    unsafe {
        MoveFileExW(
            PCWSTR(old_ext.as_ptr()),
            PCWSTR(new_ext.as_ptr()),
            Default::default(),
        )
        .map_err(|e| format!("Rename failed: {}", e.message()))?;
    }
    Ok(new_path)
}

/// Verify Recycle Bin policy and drive support before issuing a delete request (SPEC §4).
/// Never silently falls back to permanent deletion!
pub fn check_recycle_safety(paths: &[WidePath]) -> Result<(), String> {
    check_recycle_volumes(paths, recycle_lookup_path)
}

/// Like `check_recycle_safety`, but without reading each item, so that it is quick enough for the
/// UI thread. `is_link` is what the listing knows. The file worker checks each item again.
pub fn check_listed_recycle_safety(
    paths: &[WidePath],
    is_link: impl Fn(&WidePath) -> bool,
) -> Result<(), String> {
    check_recycle_volumes(paths, |item| {
        item.parent()
            .filter(|_| !is_link(item))
            .unwrap_or_else(|| item.clone())
    })
}

fn check_recycle_volumes(
    paths: &[WidePath],
    lookup_path: impl Fn(&WidePath) -> WidePath,
) -> Result<(), String> {
    if paths.is_empty() {
        return Err("No items selected.".to_string());
    }
    if is_global_recycle_policy_disabled() {
        return Err("Recycle Bin is disabled by Windows policy.".to_string());
    }
    // Volume lookups take milliseconds each, so share one between all items of a folder.
    let mut checked: HashSet<WidePath> = HashSet::new();
    for p in paths {
        let lookup = lookup_path(p);
        if !checked.contains(&lookup) {
            check_volume_recycle_safety(&lookup)?;
            checked.insert(lookup);
        }
    }
    Ok(())
}

/// Path whose volume decides whether `item` can be recycled. An ordinary item is on its parent
/// folder's volume. A drive root, a link or mounted volume, and anything unreadable must be looked
/// up itself.
fn recycle_lookup_path(item: &WidePath) -> WidePath {
    let Some(parent) = item.parent() else {
        return item.clone();
    };
    let ext = item.to_extended_wide_z();
    let mut find = WIN32_FIND_DATAW::default();
    let is_ordinary = unsafe { FindFirstFileW(PCWSTR(ext.as_ptr()), &mut find) }.is_ok_and(|h| {
        unsafe {
            let _ = FindClose(h);
        }
        (find.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) == 0
            || !is_name_surrogate_reparse(find.dwReserved0)
    });
    if is_ordinary { parent } else { item.clone() }
}

fn check_volume_recycle_safety(path: &WidePath) -> Result<(), String> {
    if !is_likely_local_fixed(path) {
        return Err("Safe recycling is restricted to local fixed drives.".to_string());
    }
    let mount = volume_mount_for_path(path);
    let drive_type = mount
        .as_ref()
        .map_or(0, |m| unsafe { GetDriveTypeW(PCWSTR(m.as_ptr())) });
    if drive_type != DRIVE_FIXED {
        return Err("Safe recycling is not available on this drive type.".to_string());
    }
    let Some(vol_guid) = mount.and_then(|m| volume_guid_for_mount(&m)) else {
        return Err("Could not verify Recycle Bin policy for this volume.".to_string());
    };
    if is_volume_nuke_on_delete(&vol_guid) {
        return Err("Recycle Bin is disabled on this drive.".to_string());
    }
    Ok(())
}

/// Permanently deletes files, normal directories, and junctions/symlinks using Win32 APIs
/// without following reparse points into link targets.
#[cfg(test)]
pub fn delete_paths_permanently_no_follow(paths: &[WidePath]) -> Result<usize, String> {
    if paths.is_empty() {
        return Err("No items selected.".to_string());
    }
    let mut deleted = 0usize;
    for path in paths {
        delete_single_no_follow(path)?;
        deleted += 1;
    }
    Ok(deleted)
}

#[cfg(test)]
fn delete_single_no_follow(path: &WidePath) -> Result<(), String> {
    let ext = path.to_extended_wide_z();
    let attrs = unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        return Err(format!("Item not found: {}", path.display_name()));
    }
    let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
    let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;

    if is_dir && !is_reparse {
        delete_dir_children_no_follow(path)?;
    }

    if (attrs & FILE_ATTRIBUTE_READONLY.0) != 0 {
        let cleared = attrs & !FILE_ATTRIBUTE_READONLY.0;
        let _ = unsafe {
            SetFileAttributesW(
                PCWSTR(ext.as_ptr()),
                windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(cleared),
            )
        };
    }

    let res = unsafe {
        if is_dir {
            RemoveDirectoryW(PCWSTR(ext.as_ptr()))
        } else {
            DeleteFileW(PCWSTR(ext.as_ptr()))
        }
    };
    res.map_err(|e| {
        format!(
            "Could not delete '{}': {}",
            path.display_name(),
            e.message()
        )
    })
}

#[cfg(test)]
fn delete_dir_children_no_follow(dir: &WidePath) -> Result<(), String> {
    let star: [u16; 1] = [b'*' as u16];
    let pattern = dir.join_child(&star).to_extended_wide_z();
    let mut find = WIN32_FIND_DATAW::default();
    let handle = unsafe { FindFirstFileW(PCWSTR(pattern.as_ptr()), &mut find) }.map_err(|e| {
        format!(
            "Could not inspect '{}': {}",
            dir.display_name(),
            e.message()
        )
    })?;

    let result = (|| {
        loop {
            let name_len = find
                .cFileName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(find.cFileName.len());
            let name = &find.cFileName[..name_len];
            let is_dot = name == [b'.' as u16] || name == [b'.' as u16, b'.' as u16];
            if !is_dot && !name.is_empty() {
                let child = dir.join_child(name);
                delete_single_no_follow(&child)?;
            }
            let ok = unsafe { FindNextFileW(handle, &mut find) };
            if ok.is_err() {
                let err = unsafe { GetLastError() };
                if err != ERROR_NO_MORE_FILES {
                    return Err(format!(
                        "Could not finish enumerating '{}': Win32 error {}",
                        dir.display_name(),
                        err.0
                    ));
                }
                break;
            }
        }
        Ok(())
    })();

    unsafe {
        let _ = FindClose(handle);
    }
    result
}

fn is_global_recycle_policy_disabled() -> bool {
    // Explorer policy NoRecycleFiles (HKCU / HKLM)
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        if read_reg_dword(
            root,
            r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer",
            "NoRecycleFiles",
        )
        .is_some_and(|v| v != 0)
        {
            return true;
        }
    }
    false
}

/// Extract `{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}` from a Win32 volume GUID path (`\\?\Volume{...}\`).
fn extract_volume_guid_from_name(vol_name: &str) -> Option<String> {
    let start = vol_name.find('{')?;
    let end = vol_name[start..].find('}')? + start;
    if end <= start + 1 {
        return None;
    }
    Some(vol_name[start..=end].to_string())
}

/// Mount point (NUL-terminated) of the volume holding `path`, falling back to the drive root `X:\`
/// if the path does not exist or the lookup failed.
fn volume_mount_for_path(path: &WidePath) -> Option<Vec<u16>> {
    let ext = path.to_extended_wide_z();
    let mut mount_buf = vec![0u16; ext.len().max(260) + 16];
    if unsafe { GetVolumePathNameW(PCWSTR(ext.as_ptr()), &mut mount_buf) }.is_ok() {
        return Some(mount_buf);
    }
    let clean = strip_extended_prefix_string(path);
    let bytes = clean.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        Some(vec![bytes[0] as u16, b':' as u16, b'\\' as u16, 0])
    } else {
        None
    }
}

/// Resolve the volume GUID (`{...}`) of a mount point so `BitBucket\Volume\{GUID}\NukeOnDelete` is
/// checked ONLY for the path's own volume.
fn volume_guid_for_mount(mount_z: &[u16]) -> Option<String> {
    let mut vol_buf = [0u16; 128];
    if unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(mount_z.as_ptr()), &mut vol_buf) }.is_err()
    {
        return None;
    }
    let len = vol_buf
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(vol_buf.len());
    let vol_str = String::from_utf16_lossy(&vol_buf[..len]);
    extract_volume_guid_from_name(&vol_str)
}

fn is_volume_nuke_on_delete(vol_guid: &str) -> bool {
    let full_sub =
        format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{vol_guid}");
    read_reg_dword(HKEY_CURRENT_USER, &full_sub, "NukeOnDelete").is_some_and(|v| v != 0)
}

/// Largest total size the current user's Recycle Bin holds on the volume of `path`, in bytes.
/// Reads the bin settings and never changes them. `None` when it cannot be determined or nothing
/// is recycled there: the bin is turned off, or the drive is not a local fixed one.
pub fn recycle_bin_capacity(path: &WidePath) -> Option<u64> {
    check_recycle_safety(std::slice::from_ref(path)).ok()?;
    let guid = volume_guid_for_mount(&volume_mount_for_path(path)?)?;
    let root: Vec<u16> = format!(r"\\?\Volume{guid}\")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut total = 0u64;
    let volume_size =
        unsafe { GetDiskFreeSpaceExW(PCWSTR(root.as_ptr()), None, Some(&mut total), None) }
            .is_ok()
            .then_some(total);
    let configured_mib = read_reg_dword(
        HKEY_CURRENT_USER,
        &format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{guid}"),
        "MaxCapacity",
    );
    let policy_percent = read_reg_dword(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer",
        "RecycleBinSize",
    );
    resolve_bin_capacity(configured_mib, policy_percent, volume_size)
}

fn resolve_bin_capacity(
    configured_mib: Option<u32>,
    policy_percent: Option<u32>,
    volume_size: Option<u64>,
) -> Option<u64> {
    // Windows writes MaxCapacity once the bin is first used. Until then use its default, 10% of
    // the first 40 GiB plus 5% of the rest: observed on real volumes, not documented.
    let default_capacity = |size: u64| {
        let first = size.min(40 << 30);
        first / 10 + (size - first) / 20
    };
    let base = configured_mib
        .map(|mib| u64::from(mib) << 20)
        .or(volume_size.map(default_capacity))?;
    match policy_percent {
        Some(percent) => Some(base.min(volume_size? / 100 * u64::from(percent.min(100)))),
        None => Some(base),
    }
}

/// Format a Win32 error code (e.g. `5`, `32`) or HRESULT (e.g. `0x80070005`) into a human-readable
/// system message using Windows `FormatMessageW` (via `windows_core::HRESULT::message`), stripping
/// trailing line breaks and falling back cleanly if unavailable.
pub fn format_win32_error(code: u32) -> String {
    if code == 0 {
        return "The operation completed successfully.".to_string();
    }
    let hr = if (code & 0x8000_0000) != 0 {
        HRESULT(code as i32)
    } else {
        HRESULT::from_win32(code)
    };
    let msg = hr.message();
    let trimmed = msg.trim_end_matches(['\r', '\n', ' ']);
    if trimmed.is_empty() {
        format!("Windows error {code} (0x{code:08X})")
    } else {
        trimmed.to_string()
    }
}

/// Dynamically query Windows Restart Manager (`rstrtmgr.dll`) to identify processes locking `path`.
/// Never blocks the UI thread if called from a worker/error path; returns an empty Vec on any error.
pub fn find_locking_processes(path: &WidePath) -> Vec<String> {
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct RmUniqueProcess {
        dw_process_id: u32,
        process_start_time: windows::Win32::Foundation::FILETIME,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct RmProcessInfo {
        process: RmUniqueProcess,
        str_app_name: [u16; 256],          // CCH_RM_MAX_APP_NAME + 1
        str_service_short_name: [u16; 64], // CCH_RM_MAX_SVC_NAME + 1
        application_type: u32,
        app_status: u32,
        ts_session_id: u32,
        b_restartable: i32,
    }

    impl Default for RmProcessInfo {
        fn default() -> Self {
            Self {
                process: RmUniqueProcess::default(),
                str_app_name: [0u16; 256],
                str_service_short_name: [0u16; 64],
                application_type: 0,
                app_status: 0,
                ts_session_id: 0,
                b_restartable: 0,
            }
        }
    }

    type FnRmStartSession = unsafe extern "system" fn(*mut u32, u32, *mut u16) -> u32;
    type FnRmRegisterResources = unsafe extern "system" fn(
        u32,
        u32,
        *const *const u16,
        u32,
        *const RmUniqueProcess,
        u32,
        *const *const u16,
    ) -> u32;
    type FnRmGetList =
        unsafe extern "system" fn(u32, *mut u32, *mut u32, *mut RmProcessInfo, *mut u32) -> u32;
    type FnRmEndSession = unsafe extern "system" fn(u32) -> u32;

    struct LibGuard(HMODULE);
    impl Drop for LibGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = FreeLibrary(self.0);
                }
            }
        }
    }

    let dll_w: Vec<u16> = "rstrtmgr.dll\0".encode_utf16().collect();
    let Ok(hmod) = (unsafe { LoadLibraryW(PCWSTR(dll_w.as_ptr())) }) else {
        return Vec::new();
    };
    let _lib_guard = LibGuard(hmod);

    let Some(p_start) = (unsafe { GetProcAddress(hmod, s!("RmStartSession")) }) else {
        return Vec::new();
    };
    let Some(p_reg) = (unsafe { GetProcAddress(hmod, s!("RmRegisterResources")) }) else {
        return Vec::new();
    };
    let Some(p_list) = (unsafe { GetProcAddress(hmod, s!("RmGetList")) }) else {
        return Vec::new();
    };
    let Some(p_end) = (unsafe { GetProcAddress(hmod, s!("RmEndSession")) }) else {
        return Vec::new();
    };

    let rm_start: FnRmStartSession = unsafe { std::mem::transmute(p_start) };
    let rm_reg: FnRmRegisterResources = unsafe { std::mem::transmute(p_reg) };
    let rm_list: FnRmGetList = unsafe { std::mem::transmute(p_list) };
    let rm_end: FnRmEndSession = unsafe { std::mem::transmute(p_end) };

    let mut session_handle: u32 = 0;
    let mut session_key = [0u16; 33]; // CCH_RM_SESSION_KEY + 1
    if unsafe { rm_start(&mut session_handle, 0, session_key.as_mut_ptr()) } != 0 {
        return Vec::new();
    }

    struct SessionGuard {
        handle: u32,
        end_fn: FnRmEndSession,
    }
    impl Drop for SessionGuard {
        fn drop(&mut self) {
            unsafe {
                (self.end_fn)(self.handle);
            }
        }
    }
    let _sess = SessionGuard {
        handle: session_handle,
        end_fn: rm_end,
    };

    let clean = strip_extended_prefix_string(path);
    let path_w: Vec<u16> = if clean.len() < 260 {
        clean.encode_utf16().chain(Some(0)).collect()
    } else {
        path.to_extended_wide_z()
    };
    let res_ptr = path_w.as_ptr();
    if unsafe {
        rm_reg(
            session_handle,
            1,
            &res_ptr,
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
        )
    } != 0
    {
        return Vec::new();
    }

    const ERROR_MORE_DATA_CODE: u32 = 234;
    let mut needed: u32 = 0;
    let mut count: u32 = 0;
    let mut reason: u32 = 0;
    let first = unsafe {
        rm_list(
            session_handle,
            &mut needed,
            &mut count,
            std::ptr::null_mut(),
            &mut reason,
        )
    };
    if first != ERROR_MORE_DATA_CODE || needed == 0 {
        return Vec::new();
    }

    let cap = (needed as usize).min(64);
    let mut infos = vec![RmProcessInfo::default(); cap];
    count = cap as u32;
    let second = unsafe {
        rm_list(
            session_handle,
            &mut needed,
            &mut count,
            infos.as_mut_ptr(),
            &mut reason,
        )
    };
    if second != 0 && second != ERROR_MORE_DATA_CODE {
        return Vec::new();
    }

    let mut out = Vec::new();
    for info in infos.iter().take((count as usize).min(cap)) {
        let len = info
            .str_app_name
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(info.str_app_name.len());
        let name = String::from_utf16_lossy(&info.str_app_name[..len])
            .trim()
            .to_string();
        let label = if name.is_empty() {
            format!("Process (PID {})", info.process.dw_process_id)
        } else {
            name
        };
        if !out
            .iter()
            .any(|existing: &String| existing.eq_ignore_ascii_case(&label))
        {
            out.push(label);
        }
    }
    out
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

/// Open the native Windows Shell Properties dialog for a single file or folder.
pub fn open_shell_properties(owner: HWND, path: &WidePath) -> Result<(), String> {
    let clean = strip_extended_prefix_string(path);
    let verb: Vec<u16> = "properties\0".encode_utf16().collect();
    let file: Vec<u16> = clean.encode_utf16().chain(Some(0)).collect();
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        hwnd: owner,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut sei) }.map_err(|e| {
        format!(
            "Failed to open Properties for '{}': {}",
            path.display_name(),
            e.message()
        )
    })
}

/// Open the native Windows Shell multi-item Properties dialog for multiple selected paths.
pub fn open_multi_shell_properties(owner: HWND, paths: &[WidePath]) -> Result<(), String> {
    if paths.is_empty() {
        return Err("No items selected.".to_string());
    }
    if paths.len() == 1 {
        return open_shell_properties(owner, &paths[0]);
    }
    let _com = ComStaGuard::enter();
    let mut pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(paths.len());
    for p in paths {
        if let Some(pidl) = parse_path_to_pidl(p) {
            pidls.push(pidl);
        }
    }
    if pidls.is_empty() {
        return Err("Could not resolve selected items for Properties.".to_string());
    }
    let const_pidls: Vec<*const ITEMIDLIST> = pidls.iter().map(|&p| p as *const _).collect();
    unsafe {
        let arr = SHCreateShellItemArrayFromIDLists(&const_pidls)
            .map_err(|e| format!("SHCreateShellItemArrayFromIDLists: {}", e.message()));
        for p in pidls {
            ILFree(Some(p));
        }
        let arr = arr?;
        let data_obj: IDataObject = arr
            .BindToHandler(None, &BHID_DataObject)
            .map_err(|e| format!("BindToHandler(BHID_DataObject): {}", e.message()))?;
        SHMultiFileProperties(&data_obj, 0)
            .map_err(|e| format!("SHMultiFileProperties: {}", e.message()))
    }
}

/// `path` as a NUL-terminated string without the `\\?\` prefix, which `cmd.exe` and many
/// programs reject. Lossless, unlike `strip_extended_prefix_string`.
fn plain_wide_z(path: &WidePath) -> Vec<u16> {
    let s = path.as_slice();
    let starts_with = |prefix: &str| s.starts_with(&prefix.encode_utf16().collect::<Vec<u16>>());
    let mut out: Vec<u16> = if starts_with(r"\\?\UNC\") {
        r"\\".encode_utf16().chain(s[8..].iter().copied()).collect()
    } else if starts_with(r"\\?\") {
        s[4..].to_vec()
    } else {
        s.to_vec()
    };
    out.push(0);
    out
}

/// Arguments for launching a file through `ShellExecuteExW` (all strings NUL-terminated).
#[derive(Debug, PartialEq, Eq)]
struct ShellLaunchPlan {
    /// `None` selects the type's default verb. `.iso`, `.vhd`, `.cpl` and fonts have no `open` verb.
    verb: Option<Vec<u16>>,
    file: Vec<u16>,
    /// The parent folder, so relative paths inside scripts resolve as they do in Explorer.
    directory: Option<Vec<u16>>,
}

fn plan_shell_launch(path: &WidePath, elevated: bool) -> ShellLaunchPlan {
    // Windows rejects a working directory of MAX_PATH or more (counting its trailing backslash and
    // NUL), which would stop the file from opening at all, so leave it unset for such folders.
    const MAX_WORKING_DIR_Z: usize = 259;
    ShellLaunchPlan {
        verb: elevated.then(|| "runas\0".encode_utf16().collect()),
        file: plain_wide_z(path),
        directory: path
            .parent()
            .map(|p| plain_wide_z(&p))
            .filter(|d| d.len() <= MAX_WORKING_DIR_Z),
    }
}

/// Error text for a failed launch, or `None` when the user cancelled it (such as the UAC prompt).
fn shell_launch_error(path: &WidePath, elevated: bool, code: HRESULT) -> Option<String> {
    if code == ERROR_CANCELLED.to_hresult() {
        return None;
    }
    let reason = format_win32_error(code.0 as u32);
    let name = path.display_name();
    Some(if elevated {
        format!("Failed to run '{name}' as administrator: {reason}")
    } else {
        format!("Could not open '{name}': {reason}")
    })
}

fn launch_via_shell(owner: HWND, path: &WidePath, elevated: bool) -> Result<(), String> {
    let plan = plan_shell_launch(path, elevated);
    let as_pcwstr =
        |s: &Option<Vec<u16>>| s.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr()));
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI,
        hwnd: owner,
        lpVerb: as_pcwstr(&plan.verb),
        lpFile: PCWSTR(plan.file.as_ptr()),
        lpDirectory: as_pcwstr(&plan.directory),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    match unsafe { ShellExecuteExW(&mut sei) } {
        Ok(()) => Ok(()),
        Err(e) => shell_launch_error(path, elevated, e.code()).map_or(Ok(()), Err),
    }
}

/// Open a file (or run a program or script) with its default shell verb, in its own folder.
/// The caller must show the error and must not hold a `RefCell` borrow.
pub fn open_with_default_verb(owner: HWND, path: &WidePath) -> Result<(), String> {
    launch_via_shell(owner, path, false)
}

/// Launch a file or executable elevated via Windows Shell `runas` verb (UAC prompt).
pub fn run_as_administrator(owner: HWND, path: &WidePath) -> Result<(), String> {
    launch_via_shell(owner, path, true)
}

/// Atomically create a new empty text file (`New Text Document.txt`, `New Text Document (2).txt`, …)
/// inside `dir` using `CREATE_NEW` and extended-length Win32 paths.
pub fn create_new_text_file(dir: &WidePath) -> Result<WidePath, String> {
    let base = "New Text Document";
    let ext_s = ".txt";
    for n in 1..10_000u32 {
        let name = if n == 1 {
            format!("{base}{ext_s}")
        } else {
            format!("{base} ({n}){ext_s}")
        };
        let name_u16: Vec<u16> = name.encode_utf16().collect();
        let full = dir.join_child(&name_u16);
        let full_ext = full.to_extended_wide_z();
        match unsafe {
            CreateFileW(
                PCWSTR(full_ext.as_ptr()),
                FILE_GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        } {
            Ok(h) => {
                unsafe {
                    let _ = CloseHandle(h);
                }
                return Ok(full);
            }
            Err(e) => {
                let we = WIN32_ERROR((e.code().0 as u32) & 0xFFFF);
                if we == ERROR_FILE_EXISTS || we == ERROR_ALREADY_EXISTS {
                    continue;
                }
                return Err(format!(
                    "Could not create text document: {}",
                    format_win32_error(e.code().0 as u32)
                ));
            }
        }
    }
    Err("Could not find a unique name for the new text document.".to_string())
}

fn suggest_unique_shortcut_path(target: &WidePath, dest_dir: &WidePath) -> WidePath {
    let raw_name = target.display_name();
    let stem = if target.is_drive_root() {
        raw_name.trim_end_matches(':').to_string()
    } else if let Some(dot) = raw_name.rfind('.')
        && dot > 0
        && dot + 1 < raw_name.len()
    {
        raw_name[..dot].to_string()
    } else {
        raw_name
    };
    let clean_stem = if stem.is_empty() {
        "Shortcut".to_string()
    } else {
        stem
    };
    let first = format!("{clean_stem} - Shortcut.lnk");
    let first_u16: Vec<u16> = first.encode_utf16().collect();
    let first_path = dest_dir.join_child(&first_u16);
    if !path_exists_no_follow(&first_path) {
        return first_path;
    }
    for n in 2..10_000u32 {
        let cand = format!("{clean_stem} - Shortcut ({n}).lnk");
        let cand_u16: Vec<u16> = cand.encode_utf16().collect();
        let cand_path = dest_dir.join_child(&cand_u16);
        if !path_exists_no_follow(&cand_path) {
            return cand_path;
        }
    }
    first_path
}

/// Create a Windows `.lnk` shortcut to `target` inside `dest_dir` via `IShellLinkW` + `IPersistFile`.
pub fn create_shortcut_lnk(target: &WidePath, dest_dir: &WidePath) -> Result<WidePath, String> {
    let _com = ComStaGuard::enter();
    let lnk_path = suggest_unique_shortcut_path(target, dest_dir);
    let target_clean = strip_extended_prefix_string(target);
    let target_w: Vec<u16> = target_clean.encode_utf16().chain(Some(0)).collect();

    let target_ext = target.to_extended_wide_z();
    let attrs = unsafe { GetFileAttributesW(PCWSTR(target_ext.as_ptr())) };
    let is_dir = attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
    let work_dir = if is_dir {
        Some(target_clean)
    } else {
        target.parent().map(|p| strip_extended_prefix_string(&p))
    };

    let lnk_save = strip_extended_prefix_string(&lnk_path);
    let lnk_w: Vec<u16> = if lnk_save.len() < 260 {
        lnk_save.encode_utf16().chain(Some(0)).collect()
    } else {
        lnk_path.to_extended_wide_z()
    };

    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("Failed to create ShellLink: {}", e.message()))?;
        link.SetPath(PCWSTR(target_w.as_ptr()))
            .map_err(|e| format!("IShellLinkW::SetPath: {}", e.message()))?;
        if let Some(wd) = work_dir {
            let wd_w: Vec<u16> = wd.encode_utf16().chain(Some(0)).collect();
            let _ = link.SetWorkingDirectory(PCWSTR(wd_w.as_ptr()));
        }
        let persist: IPersistFile = link
            .cast()
            .map_err(|e| format!("QueryInterface(IPersistFile): {}", e.message()))?;
        persist
            .Save(PCWSTR(lnk_w.as_ptr()), true)
            .map_err(|e| format!("IPersistFile::Save: {}", e.message()))?;
    }
    Ok(lnk_path)
}

pub fn is_shortcut_file(path: &WidePath) -> bool {
    crate::shell::companions::file_ext_lower(path) == "lnk"
}

/// The path stored in a Windows `.lnk` shortcut, which need not exist. Reads only the shortcut
/// itself, but must still not run on the UI thread.
/// Returns `None` for non-`.lnk` files and shortcuts to something other than a path.
pub fn read_shortcut_target(lnk_path: &WidePath) -> Option<WidePath> {
    if !is_shortcut_file(lnk_path) {
        return None;
    }
    let _com = ComStaGuard::enter();
    let lnk_clean = strip_extended_prefix_string(lnk_path);
    let load_w: Vec<u16> = if lnk_clean.len() < 260 {
        lnk_clean.encode_utf16().chain(Some(0)).collect()
    } else {
        lnk_path.to_extended_wide_z()
    };

    let link: IShellLinkW =
        unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let persist: IPersistFile = link.cast().ok()?;
    if unsafe { persist.Load(PCWSTR(load_w.as_ptr()), STGM_READ) }.is_err() {
        return None;
    }

    let mut resolved = String::new();
    let mut path_buf = [0u16; 1024];
    if unsafe { link.GetPath(&mut path_buf, std::ptr::null_mut(), 0) }.is_ok() {
        let len = path_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(path_buf.len());
        if len > 0 {
            resolved = String::from_utf16_lossy(&path_buf[..len]);
        }
    }

    if resolved.is_empty()
        && let Ok(pidl) = unsafe { link.GetIDList() }
        && !pidl.is_null()
    {
        let mut id_buf = [0u16; 260];
        let ok = unsafe { SHGetPathFromIDListW(pidl, &mut id_buf) }.as_bool();
        unsafe {
            ILFree(Some(pidl));
        }
        if ok {
            let len = id_buf.iter().position(|&c| c == 0).unwrap_or(id_buf.len());
            if len > 0 {
                resolved = String::from_utf16_lossy(&id_buf[..len]);
            }
        }
    }

    let trimmed = resolved.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut clean_target = trimmed.to_string();
    while clean_target.len() > 3 && clean_target.ends_with('\\') {
        clean_target.pop();
    }
    Some(WidePath::from_str_lossless(&clean_target))
}

fn parse_path_to_pidl(path: &WidePath) -> Option<*mut ITEMIDLIST> {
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

struct ShellMenuHost {
    cm2: Option<IContextMenu2>,
    cm3: Option<IContextMenu3>,
}

unsafe extern "system" fn shell_menu_helper_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const ShellMenuHost;
    if !ptr.is_null() {
        let host = unsafe { &*ptr };
        if let Some(ref cm3) = host.cm3
            && matches!(
                msg,
                WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR
            )
        {
            let mut lres = LRESULT(0);
            if unsafe { cm3.HandleMenuMsg2(msg, wparam, lparam, Some(&mut lres)) }.is_ok() {
                return lres;
            }
        }
        if let Some(ref cm2) = host.cm2
            && matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM)
            && unsafe { cm2.HandleMenuMsg(msg, wparam, lparam) }.is_ok()
        {
            return LRESULT(0);
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Show the native Windows Shell `IContextMenu` on demand (e.g. "More options…" / `Shift+Right-Click`)
/// for one or more selected filesystem items.
pub fn open_shell_context_menu(
    owner: HWND,
    paths: &[WidePath],
    screen_x: i32,
    screen_y: i32,
) -> Result<(), String> {
    if paths.is_empty() {
        return Err("No items selected.".to_string());
    }
    let _com = ComStaGuard::enter();

    let mut full_pidls: Vec<(&WidePath, *mut ITEMIDLIST)> = Vec::with_capacity(paths.len());
    for p in paths {
        if let Some(pidl) = parse_path_to_pidl(p) {
            full_pidls.push((p, pidl));
        }
    }
    if full_pidls.is_empty() {
        return Err("Could not resolve items for Shell context menu.".to_string());
    }

    struct PidlListGuard<'a>(Vec<(&'a WidePath, *mut ITEMIDLIST)>);
    impl Drop for PidlListGuard<'_> {
        fn drop(&mut self) {
            for (_, p) in self.0.drain(..) {
                unsafe {
                    ILFree(Some(p));
                }
            }
        }
    }
    let pidl_guard = PidlListGuard(full_pidls);

    // Bind parent folder from the first item and collect relative child PIDLs.
    // All items in a folder selection share the same parent; if mixed (e.g. search results),
    // fall back cleanly to the first item so IContextMenu stays valid.
    let mut first_child: *mut ITEMIDLIST = std::ptr::null_mut();
    let parent_folder: IShellFolder =
        unsafe { SHBindToParent(pidl_guard.0[0].1 as *const _, Some(&mut first_child)) }
            .map_err(|e| format!("SHBindToParent: {}", e.message()))?;

    let mut rel_pidls: Vec<*const ITEMIDLIST> = Vec::with_capacity(pidl_guard.0.len());
    if !first_child.is_null() {
        rel_pidls.push(first_child as *const _);
    }
    let first_parent = pidl_guard.0[0].0.parent();
    for &(item_path, full_p) in pidl_guard.0.iter().skip(1) {
        if item_path.parent() == first_parent {
            let mut child_ptr: *mut ITEMIDLIST = std::ptr::null_mut();
            if unsafe { SHBindToParent::<IShellFolder>(full_p as *const _, Some(&mut child_ptr)) }
                .is_ok()
                && !child_ptr.is_null()
            {
                rel_pidls.push(child_ptr as *const _);
            }
        }
    }
    if rel_pidls.is_empty() {
        return Err("Could not obtain child item IDs for Shell menu.".to_string());
    }

    let ctx: IContextMenu = unsafe { parent_folder.GetUIObjectOf(owner, &rel_pidls, None) }
        .map_err(|e| format!("GetUIObjectOf(IContextMenu): {}", e.message()))?;

    let hmenu =
        unsafe { CreatePopupMenu() }.map_err(|e| format!("CreatePopupMenu: {}", e.message()))?;
    struct MenuGuard(windows::Win32::UI::WindowsAndMessaging::HMENU);
    impl Drop for MenuGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyMenu(self.0);
            }
        }
    }
    let _menu_guard = MenuGuard(hmenu);

    let q_hr = unsafe { ctx.QueryContextMenu(hmenu, 0, 1, 0x7FFF, CMF_NORMAL | CMF_EXPLORE) };
    if q_hr.is_err() {
        return Err(format!("QueryContextMenu: {}", q_hr.message()));
    }

    let host = ShellMenuHost {
        cm2: ctx.cast::<IContextMenu2>().ok(),
        cm3: ctx.cast::<IContextMenu3>().ok(),
    };

    let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
    let cls_w: Vec<u16> = "LightCommanderShellMenuHost\0".encode_utf16().collect();
    static REG: Once = Once::new();
    REG.call_once(|| {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(shell_menu_helper_proc),
            hInstance: hinst,
            lpszClassName: PCWSTR(cls_w.as_ptr()),
            ..Default::default()
        };
        unsafe {
            RegisterClassExW(&wc);
        }
    });

    let helper_hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_w.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            Some(owner),
            None,
            Some(hinst),
            None,
        )
    }
    .unwrap_or(owner);

    let owns_helper = helper_hwnd != owner && !helper_hwnd.0.is_null();
    if owns_helper {
        unsafe {
            SetWindowLongPtrW(helper_hwnd, GWLP_USERDATA, &host as *const _ as isize);
        }
    }

    unsafe {
        let _ = SetForegroundWindow(owner);
    }
    let selected = unsafe {
        TrackPopupMenuEx(
            hmenu,
            (TPM_RETURNCMD | TPM_RIGHTBUTTON).0,
            screen_x,
            screen_y,
            helper_hwnd,
            None,
        )
    };

    if owns_helper {
        unsafe {
            SetWindowLongPtrW(helper_hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(helper_hwnd);
        }
    }

    let cmd_id = selected.0 as u32;
    if cmd_id >= 1 {
        let offset = (cmd_id - 1) as usize;
        let ici = CMINVOKECOMMANDINFOEX {
            cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            fMask: SEE_MASK_UNICODE,
            hwnd: owner,
            lpVerb: PCSTR(offset as *const u8),
            lpVerbW: PCWSTR(offset as *const u16),
            nShow: SW_SHOWNORMAL.0,
            ptInvoke: POINT {
                x: screen_x,
                y: screen_y,
            },
            ..Default::default()
        };
        unsafe { ctx.InvokeCommand(&ici as *const _ as *const _) }
            .map_err(|e| format!("InvokeCommand: {}", e.message()))?;
    }

    Ok(())
}

fn read_reg_dword(root: HKEY, subkey: &str, value_name: &str) -> Option<u32> {
    let sub_w: Vec<u16> = subkey.encode_utf16().chain(Some(0)).collect();
    let val_w: Vec<u16> = value_name.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(root, PCWSTR(sub_w.as_ptr()), Some(0), KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut data: u32 = 0;
        let mut size: u32 = std::mem::size_of::<u32>() as u32;
        let mut kind = REG_VALUE_TYPE(REG_DWORD.0);
        let res = RegGetValueW(
            hkey,
            None,
            PCWSTR(val_w.as_ptr()),
            RRF_RT_REG_DWORD,
            Some(&mut kind),
            Some(&mut data as *mut _ as *mut _),
            Some(&mut size),
        );
        let _ = RegCloseKey(hkey);
        if res.is_ok() { Some(data) } else { None }
    }
}

pub fn strip_extended_prefix_string(path: &WidePath) -> String {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s
    }
}

fn split_win_root_and_segments(s: &str) -> Option<(String, Vec<&str>)> {
    let trimmed = s.trim_end_matches('\\');
    if let Some(unc_rest) = trimmed.strip_prefix(r"\\") {
        let mut parts = unc_rest.split('\\').filter(|p| !p.is_empty());
        let server = parts.next()?;
        let share = parts.next()?;
        let root = format!(r"\\{server}\{share}");
        return Some((root, parts.collect()));
    }
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let root = s[..2].to_string();
        let rest = s[2..].trim_matches('\\');
        let segs: Vec<&str> = if rest.is_empty() {
            Vec::new()
        } else {
            rest.split('\\').filter(|p| !p.is_empty()).collect()
        };
        return Some((root, segs));
    }
    None
}

fn relative_windows_path(target: &WidePath, base: &WidePath) -> String {
    let target_s = strip_extended_prefix_string(target);
    let base_s = strip_extended_prefix_string(base);
    let Some((t_root, t_segs)) = split_win_root_and_segments(&target_s) else {
        return target_s;
    };
    let Some((b_root, b_segs)) = split_win_root_and_segments(&base_s) else {
        return target_s;
    };
    if !t_root.eq_ignore_ascii_case(&b_root) {
        return target_s;
    }
    let common = t_segs
        .iter()
        .zip(b_segs.iter())
        .take_while(|(a, b)| a.eq_ignore_ascii_case(b))
        .count();
    let mut parts: Vec<&str> =
        Vec::with_capacity((b_segs.len() - common) + (t_segs.len() - common));
    parts.extend(std::iter::repeat_n("..", b_segs.len() - common));
    for seg in &t_segs[common..] {
        parts.push(seg);
    }
    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("\\")
    }
}

fn find_git_repo_root(start: &WidePath) -> Option<WidePath> {
    let git_u16: Vec<u16> = ".git".encode_utf16().collect();
    let mut cur = Some(start.clone());
    while let Some(dir) = cur {
        if path_exists_no_follow(&dir.join_child(&git_u16)) {
            return Some(dir);
        }
        cur = dir.parent();
    }
    None
}

pub fn compute_relative_path(path: &WidePath, base_dir: &WidePath) -> String {
    let repo_root =
        find_git_repo_root(base_dir).or_else(|| path.parent().and_then(|p| find_git_repo_root(&p)));
    let anchor = repo_root.as_ref().unwrap_or(base_dir);
    relative_windows_path(path, anchor)
}

/// Windows Terminal reads `;` as the start of its next command, also inside quotes, and `\;` as a
/// plain `;`.
fn windows_terminal_command(dir: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new("wt.exe");
    cmd.arg("-d").arg(dir.replace(';', "\\;"));
    cmd
}

pub fn open_terminal_at(dir: &WidePath) -> Result<(), String> {
    let ext = dir.to_extended_wide_z();
    let attrs = unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) };
    if attrs == INVALID_FILE_ATTRIBUTES || (attrs & FILE_ATTRIBUTE_DIRECTORY.0) == 0 {
        return Err(format!("Folder not found: {}", dir.to_string_lossy()));
    }
    let dir_str = strip_extended_prefix_string(dir);
    if windows_terminal_command(&dir_str).spawn().is_ok() {
        return Ok(());
    }
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    if std::process::Command::new("powershell.exe")
        .arg("-NoExit")
        .current_dir(&dir_str)
        .creation_flags(CREATE_NEW_CONSOLE)
        .spawn()
        .is_ok()
    {
        return Ok(());
    }
    std::process::Command::new("cmd.exe")
        .arg("/K")
        .current_dir(&dir_str)
        .creation_flags(CREATE_NEW_CONSOLE)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to open terminal in '{dir_str}': {e}"))
}

pub fn open_with_dialog(path: &WidePath, owner: HWND) -> Result<(), String> {
    let clean = strip_extended_prefix_string(path);
    let verb: Vec<u16> = "openas\0".encode_utf16().collect();
    let file: Vec<u16> = clean.encode_utf16().chain(Some(0)).collect();
    let hinst = unsafe {
        ShellExecuteW(
            Some(owner),
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    if (hinst.0 as isize) <= 32 {
        Err(format!(
            "Open With failed for '{}' (code {}).",
            path.display_name(),
            hinst.0 as isize
        ))
    } else {
        Ok(())
    }
}

pub fn show_in_file_explorer(path: &WidePath, select_item: bool) -> Result<(), String> {
    let clean = strip_extended_prefix_string(path);
    let mut cmd = std::process::Command::new("explorer.exe");
    if select_item {
        cmd.raw_arg(format!("/select,\"{clean}\""));
    } else {
        cmd.raw_arg(format!("\"{clean}\""));
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to open File Explorer for '{clean}': {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bl087_the_terminal_gets_the_folder_as_one_argument() {
        for (dir, want) in [
            (r"C:\", r"C:\"),
            (r"C:\a b", r"C:\a b"),
            (r"C:\a;calc.exe", r"C:\a\;calc.exe"),
            (r"C:\a;b; c;", r"C:\a\;b\; c\;"),
            (r"C:\;a", r"C:\\;a"),
            (r"C:\it's 100% & (1)", r"C:\it's 100% & (1)"),
            (r"\\server\my share", r"\\server\my share"),
        ] {
            let cmd = windows_terminal_command(dir);
            assert_eq!(cmd.get_program(), "wt.exe");
            assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["-d", want], "{dir}");
        }
    }

    #[test]
    fn bl080_a_listed_link_is_looked_up_itself_and_other_items_with_their_folder() {
        let dir = WidePath::from_os_str(std::env::temp_dir().as_os_str());
        let items = ["a", "link", "b"].map(|n| dir.join_child(&[n.as_bytes()[0] as u16]));
        let looked_up = std::cell::RefCell::new(Vec::new());
        let is_link = |p: &WidePath| {
            looked_up.borrow_mut().push(p.clone());
            *p == items[1]
        };
        // None of the items exists, so this also shows that they are not read.
        assert_eq!(check_listed_recycle_safety(&items, is_link), Ok(()));
        assert_eq!(*looked_up.borrow(), items);
        let on_server = [WidePath::from_str_lossless(r"\\server\share\a.txt")];
        assert!(check_listed_recycle_safety(&on_server, |_| false).is_err());
        assert!(check_listed_recycle_safety(&[], |_| false).is_err());
    }

    #[test]
    fn bl051_bin_capacity_from_settings_policy_or_default() {
        const MIB: u64 = 1 << 20;
        const GIB: u64 = 1 << 30;
        assert_eq!(resolve_bin_capacity(Some(500), None, None), Some(500 * MIB));
        assert_eq!(resolve_bin_capacity(Some(0), None, Some(GIB)), Some(0));
        assert_eq!(resolve_bin_capacity(None, None, None), None);
        assert_eq!(resolve_bin_capacity(None, None, Some(10 * GIB)), Some(GIB));
        // Value Windows itself stored for a volume of this size.
        let default = resolve_bin_capacity(None, None, Some(4_000_768_323_584)).unwrap();
        assert_eq!(default / MIB, 192_819);
        // The policy caps the setting, and cannot be applied without the volume size.
        assert_eq!(
            resolve_bin_capacity(Some(500), Some(1), Some(100 * MIB)),
            Some(MIB)
        );
        assert_eq!(resolve_bin_capacity(Some(500), Some(1), None), None);
    }

    #[test]
    fn shell_launch_plan_uses_default_verb_and_parent_folder() {
        let z = |s: &str| -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() };
        let plan = |s: &str, elevated| plan_shell_launch(&WidePath::from_str_lossless(s), elevated);

        for name in ["build.bat", "disc.iso", "main.cpl", "font.ttf"] {
            let p = plan(&format!(r"C:\Work Dir\{name}"), false);
            assert_eq!(p.verb, None, "{name}");
            assert_eq!(p.file, z(&format!(r"C:\Work Dir\{name}")));
            assert_eq!(p.directory, Some(z(r"C:\Work Dir")));
        }
        let admin = plan(r"C:\Work\setup.exe", true);
        assert_eq!(admin.verb, Some(z("runas")));
        assert_eq!(admin.directory, Some(z(r"C:\Work")));

        assert_eq!(plan(r"C:\run.cmd", false).directory, Some(z(r"C:\")));
        let ext = plan(r"\\?\C:\Work\run.cmd", false);
        assert_eq!(ext.file, z(r"C:\Work\run.cmd"));
        assert_eq!(ext.directory, Some(z(r"C:\Work")));
        let unc = plan(r"\\?\UNC\srv\share\d\run.cmd", false);
        assert_eq!(unc.file, z(r"\\srv\share\d\run.cmd"));
        assert_eq!(unc.directory, Some(z(r"\\srv\share\d")));

        // A folder too long to be a working directory must not stop the file from opening.
        let longest = format!(r"C:\{}", "d".repeat(255));
        assert!(
            plan(&format!(r"{longest}\a.txt"), false)
                .directory
                .is_some()
        );
        assert_eq!(plan(&format!(r"{longest}d\a.txt"), false).directory, None);
    }

    #[test]
    fn shell_launch_errors_are_reported_except_user_cancel() {
        let path = WidePath::from_str_lossless(r"C:\Work\thing.xyz");
        for elevated in [false, true] {
            let err = |code| shell_launch_error(&path, elevated, HRESULT::from_win32(code));
            assert_eq!(err(1223), None, "ERROR_CANCELLED is silent");
            for code in [2, 5, 1155] {
                let msg = err(code).expect("failure must be reported");
                assert!(msg.contains("thing.xyz"), "{msg}");
                assert!(msg.contains(&format_win32_error(code)), "{msg}");
            }
        }
    }

    #[test]
    fn remove_created_folder_keeps_contents_replacements_and_links() {
        use std::os::windows::fs::OpenOptionsExt;

        let root = std::env::temp_dir().join(format!(
            "lc-undo-folder-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let root_wp = WidePath::from_os_str(root.as_os_str());
        let created = create_new_folder(&root_wp, "New folder").unwrap();
        let id = capture_file_identity(&created);
        let dir = root.join("New folder");

        // Any contents, including an empty subfolder, keep the folder.
        std::fs::write(dir.join("mine.txt"), b"user data").unwrap();
        let err = remove_created_folder(&created, id).unwrap_err();
        assert!(
            err.permanent && err.message.contains("no longer empty"),
            "{err:?}"
        );
        assert_eq!(std::fs::read(dir.join("mine.txt")).unwrap(), b"user data");
        std::fs::remove_file(dir.join("mine.txt")).unwrap();
        std::fs::create_dir(dir.join("sub")).unwrap();
        assert!(remove_created_folder(&created, id).is_err());
        assert!(dir.join("sub").is_dir());
        std::fs::remove_dir(dir.join("sub")).unwrap();

        // A folder in use is refused for now, not for good.
        let in_use = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(&dir)
            .unwrap();
        let err = remove_created_folder(&created, id).unwrap_err();
        assert!(!err.permanent, "{err:?}");
        drop(in_use);

        // An unknown identity is refused.
        assert!(remove_created_folder(&created, None).is_err());
        assert!(dir.is_dir());

        // A junction in the folder's place is refused, and its target is untouched.
        let target = root.join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("keep.txt"), b"keep").unwrap();
        let link = root.join("link");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .output()
            .unwrap()
            .status;
        assert!(status.success());
        let link_wp = WidePath::from_os_str(link.as_os_str());
        let err = remove_created_folder(&link_wp, capture_file_identity(&link_wp)).unwrap_err();
        assert!(err.permanent, "{err:?}");
        assert_eq!(std::fs::read(link.join("keep.txt")).unwrap(), b"keep");
        std::fs::remove_dir(&link).unwrap();

        // The untouched folder is removed; a different folder at the same path is not.
        remove_created_folder(&created, id).unwrap();
        assert!(!dir.exists());
        assert!(remove_created_folder(&created, id).unwrap_err().permanent);
        let other = root.join("other");
        std::fs::create_dir(&other).unwrap();
        std::fs::rename(&other, &dir).unwrap();
        assert!(remove_created_folder(&created, id).is_err());
        assert!(dir.is_dir());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn recycle_lookup_uses_the_parent_only_for_ordinary_items() {
        let root = std::env::temp_dir().join(format!(
            "lc-recycle-lookup-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a.txt"), b"a").unwrap();
        // A mounted volume is a directory with the same reparse tag as a junction.
        let link = root.join("link");
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(root.join("sub"))
            .output()
            .unwrap();
        assert!(out.status.success());

        let wp = |p: &std::path::Path| WidePath::from_os_str(p.as_os_str());
        let root_wp = wp(&root);
        for name in ["a.txt", "sub"] {
            assert_eq!(
                recycle_lookup_path(&wp(&root.join(name))),
                root_wp,
                "{name}"
            );
        }
        for own in [link.clone(), root.join("missing.txt")] {
            assert_eq!(recycle_lookup_path(&wp(&own)), wp(&own));
        }
        let drive = WidePath::from_str_lossless(r"C:\");
        assert_eq!(recycle_lookup_path(&drive), drive);

        std::fs::remove_dir(&link).unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn filename_validation_and_stem_selection() {
        assert!(validate_entry_name("notes.txt").is_ok());
        assert!(validate_entry_name(".gitignore").is_ok());
        assert!(validate_entry_name("").is_err());
        assert!(validate_entry_name(".").is_err());
        assert!(validate_entry_name("..").is_err());
        assert!(validate_entry_name("a/b").is_err());
        assert!(validate_entry_name("CON").is_err());
        assert!(validate_entry_name("nul.txt").is_err());
        assert!(validate_entry_name("trail.").is_err());
        assert!(validate_entry_name("trail ").is_err());

        assert_eq!(rename_stem_selection("report.txt", false), (0, 6));
        assert_eq!(rename_stem_selection(".gitignore", false), (0, 10));
        assert_eq!(rename_stem_selection("folder.v2", true), (0, 9));
        assert!(extension_changed("a.txt", "a.md", false));
        assert!(!extension_changed("a.txt", "b.TXT", false));
        assert!(!extension_changed("d.v1", "d.v2", true));
    }

    #[test]
    fn new_folder_and_case_only_rename_without_overwrite() {
        let root = std::env::temp_dir().join(format!("lc-fops-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let root_wp = WidePath::from_os_str(root.as_os_str());

        let s1 = suggest_unique_folder_name(&root_wp);
        assert_eq!(s1, "New folder");
        let f1 = create_new_folder(&root_wp, &s1).unwrap();
        assert!(path_exists_no_follow(&f1));
        assert!(create_new_folder(&root_wp, "New folder").is_err());
        assert_eq!(suggest_unique_folder_name(&root_wp), "New folder (2)");

        // Create file & test case-only rename + collision rejection
        let file_a = root.join("Alpha.txt");
        let file_b = root.join("Beta.txt");
        std::fs::write(&file_a, b"A").unwrap();
        std::fs::write(&file_b, b"B").unwrap();

        let id_a = capture_file_identity(&WidePath::from_os_str(file_a.as_os_str()));
        let a_u16: Vec<u16> = "Alpha.txt".encode_utf16().collect();
        // Collision with existing Beta.txt must fail without overwriting B!
        assert!(rename_item_safe(&root_wp, &a_u16, "Beta.txt", id_a).is_err());
        assert_eq!(std::fs::read(&file_b).unwrap(), b"B");

        // Case-only rename Alpha.txt -> alpha.txt succeeds
        let renamed = rename_item_safe(&root_wp, &a_u16, "alpha.txt", id_a).unwrap();
        assert_eq!(renamed.display_name(), "alpha.txt");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn deep_path_and_replaced_source_identity_guard() {
        let base = std::env::temp_dir().join(format!("lc-f1-deep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let seg = "nested_segment_0123456789abcdef_0123456789abcdef";
        let mut deep_wp = WidePath::from_os_str(base.as_os_str());
        for _ in 0..7 {
            let s_u16: Vec<u16> = seg.encode_utf16().collect();
            let ext = deep_wp.to_extended_wide_z();
            let _ = unsafe {
                windows::Win32::Storage::FileSystem::CreateDirectoryW(PCWSTR(ext.as_ptr()), None)
            };
            deep_wp = deep_wp.join_child(&s_u16);
        }
        let deep_ext = deep_wp.to_extended_wide_z();
        // Ensure leaf dir exists via recursive std::fs on extended path
        let deep_str = deep_wp.to_string_lossy();
        assert!(deep_str.len() > 270);
        let ext_path = format!(r"\\?\{deep_str}");
        std::fs::create_dir_all(&ext_path).unwrap();
        let _ = deep_ext;

        let created = create_new_folder(&deep_wp, "DeepChild").unwrap();
        assert!(path_exists_no_follow(&created));

        let target_wp = deep_wp.join_child(&"item.txt".encode_utf16().collect::<Vec<u16>>());
        std::fs::write(format!(r"\\?\{}", target_wp.to_string_lossy()), b"v1").unwrap();
        let old_id = capture_file_identity(&target_wp).expect("capture identity");

        // Replace target with a new file (different creation/file id)
        std::fs::remove_file(format!(r"\\?\{}", target_wp.to_string_lossy())).unwrap();
        std::fs::write(
            format!(r"\\?\{}", target_wp.to_string_lossy()),
            b"v2-replaced",
        )
        .unwrap();
        let new_id = capture_file_identity(&target_wp).expect("new identity");
        assert_ne!(old_id, new_id);

        // Stale FileIdentity must block rename
        let item_u16: Vec<u16> = "item.txt".encode_utf16().collect();
        let err = rename_item_safe(&deep_wp, &item_u16, "renamed.txt", Some(old_id));
        assert!(err.is_err());

        // Matching identity succeeds even on >260 char path
        let renamed = rename_item_safe(&deep_wp, &item_u16, "renamed.txt", Some(new_id)).unwrap();
        assert!(path_exists_no_follow(&renamed));

        let _ = std::fs::remove_dir_all(format!(r"\\?\{}", base.to_string_lossy()));
    }

    #[test]
    fn permanent_delete_no_follow_preserves_junction_target() {
        let base = std::env::temp_dir().join(format!("lc-perm-del-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let target_dir = base.join("TargetDir");
        let nested_dir = base.join("NestedDir");
        let sub_dir = nested_dir.join("Sub");
        std::fs::create_dir_all(&target_dir).unwrap();
        std::fs::create_dir_all(&sub_dir).unwrap();
        let sentinel = target_dir.join("keep.txt");
        let leaf = sub_dir.join("leaf.txt");
        std::fs::write(&sentinel, b"safe").unwrap();
        std::fs::write(&leaf, b"bye").unwrap();

        let junction = base.join("LinkToTarget");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&target_dir)
            .output()
            .unwrap();
        assert!(status.status.success(), "mklink /J failed");

        let del_paths = vec![
            WidePath::from_os_str(nested_dir.as_os_str()),
            WidePath::from_os_str(junction.as_os_str()),
        ];
        let count = delete_paths_permanently_no_follow(&del_paths).unwrap();
        assert_eq!(count, 2);
        assert!(!nested_dir.exists());
        assert!(!junction.exists());
        assert!(sentinel.exists(), "junction target sentinel was touched!");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn compute_relative_path_git_and_plain() {
        let base = std::env::temp_dir().join(format!("lc-relpath-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        // 1. Inside a git repo (with .git directory)
        let repo = base.join("repo");
        let sub = repo.join("src").join("shell");
        let target = sub.join("file_ops.rs");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(&target, b"").unwrap();

        assert_eq!(
            compute_relative_path(
                &WidePath::from_os_str(target.as_os_str()),
                &WidePath::from_os_str(sub.as_os_str()),
            ),
            r"src\shell\file_ops.rs"
        );
        assert_eq!(
            compute_relative_path(
                &WidePath::from_os_str(repo.as_os_str()),
                &WidePath::from_os_str(sub.as_os_str()),
            ),
            "."
        );

        // 2. Outside any git repo -> relative to base_dir
        let plain = base.join("plain");
        let plain_sub = plain.join("a").join("b");
        let plain_file = plain_sub.join("notes.txt");
        let plain_sibling = plain.join("other").join("x.txt");
        std::fs::create_dir_all(&plain_sub).unwrap();
        std::fs::create_dir_all(plain.join("other")).unwrap();
        std::fs::write(&plain_file, b"").unwrap();
        std::fs::write(&plain_sibling, b"").unwrap();

        assert_eq!(
            compute_relative_path(
                &WidePath::from_os_str(plain_file.as_os_str()),
                &WidePath::from_os_str(plain.as_os_str()),
            ),
            r"a\b\notes.txt"
        );
        assert_eq!(
            compute_relative_path(
                &WidePath::from_os_str(plain_sibling.as_os_str()),
                &WidePath::from_os_str(plain_sub.as_os_str()),
            ),
            r"..\..\other\x.txt"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn volume_guid_extraction_and_win32_error_formatting() {
        assert_eq!(
            extract_volume_guid_from_name(r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\"),
            Some("{12345678-1234-1234-1234-123456789abc}".to_string())
        );
        assert_eq!(extract_volume_guid_from_name(r"C:\"), None);

        let sys_root = WidePath::from_str_lossless(r"C:\");
        let guid = volume_mount_for_path(&sys_root).and_then(|m| volume_guid_for_mount(&m));
        assert!(
            guid.as_deref()
                .is_some_and(|g| g.starts_with('{') && g.ends_with('}')),
            "expected volume GUID for C:\\, got {guid:?}"
        );

        let err5 = format_win32_error(5);
        assert!(!err5.is_empty() && !err5.ends_with('\n'));
        let err32 = format_win32_error(32);
        assert!(!err32.is_empty() && !err32.ends_with('\n'));
        let hr5 = format_win32_error(0x8007_0005);
        assert!(!hr5.is_empty() && !hr5.ends_with('\n'));
    }

    #[test]
    fn create_new_text_file_shortcut_and_locking_processes() {
        let base = std::env::temp_dir().join(format!("lc-fops-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let base_wp = WidePath::from_os_str(base.as_os_str());

        // New text file increments cleanly
        let f1 = create_new_text_file(&base_wp).unwrap();
        assert_eq!(f1.display_name(), "New Text Document.txt");
        assert!(path_exists_no_follow(&f1));
        let f2 = create_new_text_file(&base_wp).unwrap();
        assert_eq!(f2.display_name(), "New Text Document (2).txt");
        assert!(path_exists_no_follow(&f2));

        // Shortcut creation (.lnk) + unique suffix
        let lnk1 = create_shortcut_lnk(&f1, &base_wp).unwrap();
        assert_eq!(lnk1.display_name(), "New Text Document - Shortcut.lnk");
        assert!(path_exists_no_follow(&lnk1));
        let lnk2 = create_shortcut_lnk(&f1, &base_wp).unwrap();
        assert_eq!(lnk2.display_name(), "New Text Document - Shortcut (2).lnk");
        assert!(path_exists_no_follow(&lnk2));

        // Restart Manager query succeeds cleanly on locked file (best-effort; must not panic)
        let _lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(f1.to_os_string())
            .unwrap();
        let _lockers = find_locking_processes(&f1);
        drop(_lock);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn read_shortcut_target_reads_shortcuts_only_and_not_what_they_lead_to() {
        let base = std::env::temp_dir().join(format!(
            "lc-fops-lnk-resolve-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let sub_dir = base.join("TargetFolder");
        std::fs::create_dir_all(&sub_dir).unwrap();
        let file_path = base.join("note.txt");
        std::fs::write(&file_path, b"hello").unwrap();

        let base_wp = WidePath::from_os_str(base.as_os_str());
        let dir_wp = WidePath::from_os_str(sub_dir.as_os_str());
        let file_wp = WidePath::from_os_str(file_path.as_os_str());

        let dir_lnk = create_shortcut_lnk(&dir_wp, &base_wp).unwrap();
        let file_lnk = create_shortcut_lnk(&file_wp, &base_wp).unwrap();

        for (lnk, target) in [(&dir_lnk, &sub_dir), (&file_lnk, &file_path)] {
            let resolved = read_shortcut_target(lnk).expect("the shortcut has a target");
            assert_eq!(
                std::fs::canonicalize(resolved.to_string_lossy()).unwrap(),
                std::fs::canonicalize(target).unwrap()
            );
        }
        assert_eq!(read_shortcut_target(&file_wp), None);
        std::fs::remove_dir(&sub_dir).unwrap();
        assert!(read_shortcut_target(&dir_lnk).is_some());

        let _ = std::fs::remove_dir_all(&base);
    }
}
