use crate::fs::drives::{DRIVE_FIXED, is_likely_local_fixed};
use crate::model::location::WidePath;
use std::os::windows::process::CommandExt;
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, HANDLE, HWND, WIN32_ERROR};
#[cfg(test)]
use windows::Win32::Foundation::{ERROR_NO_MORE_FILES, GetLastError};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GetDriveTypeW, GetFileAttributesW, GetFileInformationByHandle,
    INVALID_FILE_ATTRIBUTES, MoveFileExW, OPEN_EXISTING,
};
#[cfg(test)]
use windows::Win32::Storage::FileSystem::{
    DeleteFileW, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FindClose, FindFirstFileW,
    FindNextFileW, RemoveDirectoryW, SetFileAttributesW, WIN32_FIND_DATAW,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_DWORD, REG_VALUE_TYPE,
    RRF_RT_REG_DWORD, RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::PCWSTR;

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

pub fn capture_file_identity(path: &WidePath) -> Option<FileIdentity> {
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
        )
        .ok()?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        let res = GetFileInformationByHandle(h, &mut info);
        let _ = CloseHandle(h);
        res.ok()?;
        Some(FileIdentity {
            volume_serial: info.dwVolumeSerialNumber,
            index_high: info.nFileIndexHigh,
            index_low: info.nFileIndexLow,
        })
    }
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
    let is_case_only = old_str.eq_ignore_ascii_case(new_name) && old_str != new_name;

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
    if paths.is_empty() {
        return Err("No items selected.".to_string());
    }
    if is_recycle_policy_disabled() {
        return Err("Recycle Bin is disabled by Windows policy.".to_string());
    }
    for p in paths {
        if !is_likely_local_fixed(p) {
            return Err("Safe recycling is restricted to local fixed drives.".to_string());
        }
        let s = p.as_slice();
        if s.len() >= 2 && s[1] == b':' as u16 {
            let root = [s[0], b':' as u16, b'\\' as u16, 0];
            if unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } != DRIVE_FIXED {
                return Err("Safe recycling is not available on this drive type.".to_string());
            }
        }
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

fn is_recycle_policy_disabled() -> bool {
    // 1. Explorer policy NoRecycleFiles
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
    // 2. BitBucket NukeOnDelete on any configured volume? Check if ANY volume has NukeOnDelete == 1
    // Wait: better to check HKCU BitBucket\Volume\* if NukeOnDelete == 1 when matching volume,
    // or check conservative global policy: if global BitBucket\NukeOnDelete == 1.
    let bitbucket_key: Vec<u16> =
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume"
            .encode_utf16()
            .chain(Some(0))
            .collect();
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(bitbucket_key.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_ok()
        {
            let mut idx = 0u32;
            let mut name_buf = [0u16; 128];
            let mut nuke_all = false;
            loop {
                let mut len = name_buf.len() as u32;
                let res = RegEnumKeyExW(
                    hkey,
                    idx,
                    Some(windows::core::PWSTR(name_buf.as_mut_ptr())),
                    &mut len,
                    None,
                    None,
                    None,
                    None,
                );
                if res.is_err() {
                    break;
                }
                let sub = String::from_utf16_lossy(&name_buf[..len as usize]);
                let full_sub = format!(
                    r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{sub}"
                );
                if read_reg_dword(HKEY_CURRENT_USER, &full_sub, "NukeOnDelete")
                    .is_some_and(|v| v != 0)
                {
                    nuke_all = true;
                    break;
                }
                idx += 1;
            }
            let _ = RegCloseKey(hkey);
            if nuke_all {
                return true;
            }
        }
    }
    false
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

pub fn open_terminal_at(dir: &WidePath) -> Result<(), String> {
    let ext = dir.to_extended_wide_z();
    let attrs = unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) };
    if attrs == INVALID_FILE_ATTRIBUTES || (attrs & FILE_ATTRIBUTE_DIRECTORY.0) == 0 {
        return Err(format!("Folder not found: {}", dir.to_string_lossy()));
    }
    let dir_str = strip_extended_prefix_string(dir);
    if std::process::Command::new("wt.exe")
        .arg("-d")
        .arg(&dir_str)
        .spawn()
        .is_ok()
    {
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
}
