use crate::model::entry::{EntryRecord, FILE_ATTR_DIRECTORY, RawBatch};
use crate::model::location::WidePath;
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Pictures, FOLDERID_Profile,
    KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};
use windows::core::{GUID, PCWSTR};

pub const DRIVE_REMOVABLE: u32 = 2;
pub const DRIVE_FIXED: u32 = 3;
pub const DRIVE_REMOTE: u32 = 4;
pub const DRIVE_CDROM: u32 = 5;

#[derive(Clone, Debug)]
pub struct DriveInfo {
    pub root: WidePath,
    pub label: String,
    pub drive_type: u32,
}

#[derive(Clone, Debug)]
pub struct KnownFolderSeed {
    pub name: &'static str,
    pub path: WidePath,
}

pub fn query_known_folder(folder_id: &GUID) -> Option<WidePath> {
    unsafe {
        let Ok(pwstr) = SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, None) else {
            return None;
        };
        let slice = pwstr.as_wide();
        let wp = WidePath::from_slice(slice);
        CoTaskMemFree(Some(pwstr.0 as *const _));
        Some(wp)
    }
}

pub fn default_startup_downloads() -> Option<WidePath> {
    query_known_folder(&FOLDERID_Downloads)
}

pub fn default_user_profile() -> Option<WidePath> {
    query_known_folder(&FOLDERID_Profile)
}

pub fn query_default_pinned_folders() -> Vec<KnownFolderSeed> {
    let mut out = Vec::with_capacity(4);
    for (name, guid) in [
        ("Desktop", &FOLDERID_Desktop),
        ("Downloads", &FOLDERID_Downloads),
        ("Documents", &FOLDERID_Documents),
        ("Pictures", &FOLDERID_Pictures),
    ] {
        if let Some(path) = query_known_folder(guid) {
            out.push(KnownFolderSeed { name, path });
        }
    }
    out
}

/// Fast drive type check without calling GetDiskFreeSpaceExW.
pub fn is_likely_local_fixed(path: &WidePath) -> bool {
    if path.is_unc() {
        return false;
    }
    let s = path.as_slice();
    if s.len() >= 2 && s[1] == b':' as u16 {
        let root = [s[0], b':' as u16, b'\\' as u16, 0];
        let dtype = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
        return dtype == DRIVE_FIXED;
    }
    false
}

/// Enumerate logical drives lazily (never querying drive capacity).
pub fn enumerate_drives() -> Vec<DriveInfo> {
    let mask = unsafe { GetLogicalDrives() };
    let mut drives = Vec::new();
    for bit in 0..26u32 {
        if (mask & (1 << bit)) == 0 {
            continue;
        }
        let letter = (b'A' + bit as u8) as char;
        let root_str = format!("{letter}:\\");
        let root = WidePath::from_str_lossless(&root_str);
        let root_z = root.to_wide_z();
        let drive_type = unsafe { GetDriveTypeW(PCWSTR(root_z.as_ptr())) };

        // Query volume label only for local fixed drives; avoid stalling on sleeping network/optical drives
        let mut vol_name_buf = [0u16; 128];
        let got_vol = if drive_type == DRIVE_FIXED {
            unsafe {
                GetVolumeInformationW(
                    PCWSTR(root_z.as_ptr()),
                    Some(&mut vol_name_buf),
                    None,
                    None,
                    None,
                    None,
                )
                .is_ok()
            }
        } else {
            false
        };
        let vol_name = if got_vol {
            let len = vol_name_buf
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(vol_name_buf.len());
            String::from_utf16_lossy(&vol_name_buf[..len])
        } else {
            String::new()
        };

        let label = if !vol_name.is_empty() {
            format!("({letter}:) {vol_name}")
        } else {
            match drive_type {
                DRIVE_FIXED => format!("({letter}:) Local Disk"),
                DRIVE_REMOVABLE => format!("({letter}:) Removable Drive"),
                DRIVE_REMOTE => format!("({letter}:) Network Drive"),
                DRIVE_CDROM => format!("({letter}:) Optical Drive"),
                _ => format!("({letter}:)"),
            }
        };
        drives.push(DriveInfo {
            root,
            label,
            drive_type,
        });
    }
    drives
}

/// Convert logical drives into a RawBatch for the `This PC` virtual listing.
pub fn drives_to_raw_batch(drives: &[DriveInfo]) -> RawBatch {
    let mut batch = RawBatch {
        name_arena: Vec::new(),
        entries: Vec::with_capacity(drives.len()),
    };
    for d in drives {
        // Store actual root `C:\` in name_arena? Wait: for This PC we store `C:\` as the key,
        // and ListView formats drive roots nicely! Keeping `C:\` makes navigation trivial.
        let u = d.root.as_slice();
        if let (Ok(off), Ok(len)) = (
            u32::try_from(batch.name_arena.len()),
            u16::try_from(u.len()),
        ) {
            batch.name_arena.extend_from_slice(u);
            batch.entries.push(EntryRecord {
                name_offset: off,
                name_len: len,
                ext_offset: u16::MAX,
                attrs: FILE_ATTR_DIRECTORY,
                reparse_tag: d.drive_type,
                size: 0,
                modified_ft: 0,
            });
        }
    }
    batch
}
