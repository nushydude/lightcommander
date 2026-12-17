use crate::model::entry::{EntryRecord, FILE_ATTR_DIRECTORY, RawBatch};
use crate::model::location::WidePath;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, FreeLibrary, HMODULE};
use windows::Win32::Storage::FileSystem::{
    BusTypeUsb, CreateFileW, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW, OPEN_EXISTING,
    SetVolumeLabelW,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_DEVICE_DESCRIPTOR,
    STORAGE_PROPERTY_QUERY, StorageDeviceProperty,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::SystemInformation::GetWindowsDirectoryW;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Pictures, FOLDERID_Profile,
    KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};
use windows::core::{BOOL, GUID, PCWSTR, s, w};

pub const DRIVE_REMOVABLE: u32 = 2;
pub const DRIVE_FIXED: u32 = 3;
pub const DRIVE_REMOTE: u32 = 4;
pub const DRIVE_CDROM: u32 = 5;
pub const DRIVE_RAMDISK: u32 = 6;

/// How long probed free/total capacities remain fresh before a background refresh is needed.
pub const DRIVE_SPACE_CACHE_TTL: Duration = Duration::from_secs(10);

/// Drive catalog row. Capacity and bus probes stay off the UI thread.
#[derive(Clone, Debug)]
pub struct DriveInfo {
    pub root: WidePath,
    pub volume_name: String,
    pub drive_type: u32,
    pub total_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
    pub ejectable: bool,
    pub is_system: bool,
    pub probed_label: bool,
    pub probed_space: bool,
    pub probed_space_at: Option<Instant>,
    pub probed_bus: bool,
}

#[derive(Clone, Debug)]
pub struct KnownFolderSeed {
    pub name: &'static str,
    pub path: WidePath,
}

impl DriveInfo {
    pub fn letter(&self) -> char {
        drive_letter(&self.root).unwrap_or('?')
    }

    pub fn tree_label(&self) -> String {
        let kind = drive_kind_name(self.drive_type);
        let name = if self.volume_name.trim().is_empty() {
            kind
        } else {
            self.volume_name.trim()
        };
        format!("({}): {name}", self.letter())
    }

    pub fn list_name(&self) -> String {
        format_drive_list_name(self.letter(), self.volume_name.trim(), self.drive_type)
    }
}

pub fn drive_letter(root: &WidePath) -> Option<char> {
    let s = root.as_slice();
    if s.len() >= 2 && s[1] == b':' as u16 {
        Some((s[0] as u8 as char).to_ascii_uppercase())
    } else {
        None
    }
}

pub fn same_drive_letter(path: &WidePath, root: &WidePath) -> bool {
    match (drive_letter(path), drive_letter(root)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

pub fn drive_kind_name(drive_type: u32) -> &'static str {
    match drive_type {
        DRIVE_FIXED => "Local Disk",
        DRIVE_REMOVABLE => "Removable Drive",
        DRIVE_REMOTE => "Network Drive",
        DRIVE_CDROM => "Optical Drive",
        DRIVE_RAMDISK => "RAM Disk",
        _ => "Drive",
    }
}

pub fn format_drive_list_name(letter: char, volume_name: &str, drive_type: u32) -> String {
    let kind = drive_kind_name(drive_type);
    let vol = volume_name.trim();
    if vol.is_empty() || vol.eq_ignore_ascii_case(kind) {
        format!("{kind} ({letter}:)")
    } else {
        format!("{vol} ({letter}:)")
    }
}

pub fn format_drive_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    const TB: f64 = 1024.0 * 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= TB {
        format_sig3(b / TB, "TB")
    } else if b >= GB {
        format_sig3(b / GB, "GB")
    } else if b >= MB {
        format_sig3(b / MB, "MB")
    } else if b >= KB {
        format!("{} KB", (b / KB).round() as u64)
    } else {
        format!("{bytes} B")
    }
}

fn format_sig3(val: f64, label: &str) -> String {
    if val >= 100.0 {
        format!("{} {label}", val.round() as u64)
    } else if val >= 10.0 {
        format!("{val:.1} {label}")
    } else {
        format!("{val:.2} {label}")
    }
}

pub fn format_drive_space(free: Option<u64>, total: Option<u64>) -> String {
    match (free, total) {
        (Some(free), Some(total)) if total > 0 => {
            format!(
                "{} free of {}",
                format_drive_bytes(free),
                format_drive_bytes(total)
            )
        }
        _ => String::new(),
    }
}

pub fn format_free_suffix(free: Option<u64>) -> String {
    match free {
        Some(free) => format!("{} free", format_drive_bytes(free)),
        None => String::new(),
    }
}

/// Name, type, and size-column text for a This PC row.
/// Non-detail views have no size column, so free space is appended to the name.
pub fn this_pc_row_text(
    letter: char,
    drive_type: u32,
    volume_name: &str,
    free: Option<u64>,
    total: Option<u64>,
    space_in_name: bool,
) -> (String, String, String) {
    let mut name = format_drive_list_name(letter, volume_name, drive_type);
    let kind = drive_kind_name(drive_type).to_string();
    let space = format_drive_space(free, total);
    if space_in_name {
        let suffix = format_free_suffix(free);
        if !suffix.is_empty() {
            name = format!("{name} — {suffix}");
        }
    }
    (name, kind, space)
}

/// Fixed and removable letters C–Z only. Network, optical, and floppy letters can stall.
pub fn should_probe_media(drive_type: u32, letter: char) -> bool {
    if matches!(letter, 'A' | 'B') {
        return false;
    }
    matches!(drive_type, DRIVE_FIXED | DRIVE_REMOVABLE)
}

pub fn eject_allowed(info: &DriveInfo) -> bool {
    if info.is_system || !info.ejectable {
        return false;
    }
    let letter = info.letter();
    if matches!(letter, 'A' | 'B' | '?') {
        return false;
    }
    matches!(info.drive_type, DRIVE_REMOVABLE | DRIVE_FIXED | DRIVE_CDROM)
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

pub fn system_drive_letter() -> Option<char> {
    static CACHED: OnceLock<Option<char>> = OnceLock::new();
    *CACHED.get_or_init(|| {
        let mut buf = [0u16; 260];
        let n = unsafe { GetWindowsDirectoryW(Some(&mut buf)) };
        if n == 0 || n as usize >= buf.len() {
            return None;
        }
        if buf[1] == b':' as u16 {
            Some((buf[0] as u8 as char).to_ascii_uppercase())
        } else {
            None
        }
    })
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

/// Logical drives without capacity or removable-media I/O.
/// Volume labels are read only for fixed drives, which the OS caches locally.
pub fn enumerate_drives() -> Vec<DriveInfo> {
    let mask = unsafe { GetLogicalDrives() };
    let system = system_drive_letter();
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
        let is_system = system == Some(letter);
        let (volume_name, probed_label) = if drive_type == DRIVE_FIXED {
            (read_volume_label(&root), true)
        } else {
            (String::new(), false)
        };
        let ejectable = !is_system
            && ((drive_type == DRIVE_REMOVABLE && should_probe_media(drive_type, letter))
                || (drive_type == DRIVE_CDROM && !matches!(letter, 'A' | 'B')));
        drives.push(DriveInfo {
            root,
            volume_name,
            drive_type,
            total_bytes: None,
            free_bytes: None,
            ejectable,
            is_system,
            probed_label,
            probed_space: false,
            probed_space_at: None,
            probed_bus: false,
        });
    }
    drives
}

/// Fill label, free/total space, and USB ejectability. Caller must not be the UI thread.
pub fn probe_drive_details(info: &mut DriveInfo) {
    let letter = info.letter();
    if info.is_system || system_drive_letter() == Some(letter) {
        info.is_system = true;
    }
    if !should_probe_media(info.drive_type, letter) {
        info.probed_label = true;
        info.probed_space = true;
        info.probed_bus = true;
        info.ejectable =
            !info.is_system && info.drive_type == DRIVE_CDROM && !matches!(letter, 'A' | 'B');
        return;
    }
    if !info.probed_label {
        if info.volume_name.is_empty() {
            info.volume_name = read_volume_label(&info.root);
        }
        info.probed_label = true;
    }
    if !info.probed_space {
        if let Some((free, total)) = read_space(&info.root) {
            info.free_bytes = Some(free);
            info.total_bytes = Some(total);
        }
        info.probed_space = true;
        info.probed_space_at = Some(Instant::now());
    }
    if !info.probed_bus {
        info.ejectable = if info.is_system {
            false
        } else if info.drive_type == DRIVE_REMOVABLE {
            true
        } else {
            volume_is_usb(&info.root)
        };
        info.probed_bus = true;
    }
}

pub fn merge_drive_lists(previous: &[DriveInfo], incoming: &[DriveInfo]) -> Vec<DriveInfo> {
    incoming
        .iter()
        .map(|inc| {
            previous
                .iter()
                .find(|prev| prev.letter() == inc.letter())
                .map(|prev| merge_drive(prev, inc))
                .unwrap_or_else(|| inc.clone())
        })
        .collect()
}

fn merge_drive(prev: &DriveInfo, inc: &DriveInfo) -> DriveInfo {
    let mut out = inc.clone();
    // A new device on the same letter must not inherit the previous volume's eject flag.
    let same_kind = prev.drive_type == inc.drive_type;
    if same_kind && !inc.probed_label && prev.probed_label {
        out.volume_name = prev.volume_name.clone();
        out.probed_label = true;
    }
    if same_kind && !inc.probed_space && prev.probed_space {
        out.free_bytes = prev.free_bytes;
        out.total_bytes = prev.total_bytes;
        out.probed_space = true;
        out.probed_space_at = prev.probed_space_at;
    }
    if same_kind && !inc.probed_bus && prev.probed_bus {
        out.ejectable = prev.ejectable;
        out.probed_bus = true;
        out.is_system = prev.is_system || inc.is_system;
    }
    if inc.is_system || (same_kind && prev.is_system) {
        out.is_system = true;
        out.ejectable = false;
    }
    out
}

/// Returns true when the drive catalog is empty or any probeable drive's capacity cache has expired.
pub fn drive_space_cache_expired(drives: &[DriveInfo], now: Instant, ttl: Duration) -> bool {
    if drives.is_empty() {
        return true;
    }
    drives
        .iter()
        .filter(|d| should_probe_media(d.drive_type, d.letter()))
        .any(|d| {
            d.probed_space_at
                .is_none_or(|at| now.saturating_duration_since(at) >= ttl)
        })
}

/// Marks cached capacities stale so the next check re-probes without blanking existing bars.
pub fn invalidate_drive_space_cache(drives: &mut [DriveInfo]) {
    for drive in drives {
        drive.probed_space_at = None;
    }
}

fn read_volume_label(root: &WidePath) -> String {
    let root_z = root.to_wide_z();
    let mut vol_name_buf = [0u16; 128];
    let got = unsafe {
        GetVolumeInformationW(
            PCWSTR(root_z.as_ptr()),
            Some(&mut vol_name_buf),
            None,
            None,
            None,
            None,
        )
        .is_ok()
    };
    if !got {
        return String::new();
    }
    let len = vol_name_buf
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(vol_name_buf.len());
    String::from_utf16_lossy(&vol_name_buf[..len])
}

fn read_space(root: &WidePath) -> Option<(u64, u64)> {
    let root_z = root.to_wide_z();
    let mut free = 0u64;
    let mut total = 0u64;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(root_z.as_ptr()),
            Some(&mut free),
            Some(&mut total),
            None,
        )
        .is_ok()
    };
    if ok && total > 0 {
        Some((free, total))
    } else {
        None
    }
}

pub(crate) fn volume_is_usb(root: &WidePath) -> bool {
    let Some(letter) = drive_letter(root) else {
        return false;
    };
    let path: Vec<u16> = format!("\\\\.\\{letter}:\0").encode_utf16().collect();
    let handle = unsafe {
        CreateFileW(
            PCWSTR(path.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        )
    };
    let Ok(handle) = handle else {
        return false;
    };
    if handle.is_invalid() {
        return false;
    }
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut out = [0u64; 64];
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(&query as *const _ as *const _),
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some(out.as_mut_ptr().cast()),
            (out.len() * std::mem::size_of::<u64>()) as u32,
            Some(&mut returned),
            None,
        )
        .is_ok()
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    if !ok || (returned as usize) < std::mem::size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
        return false;
    }
    let desc = unsafe { &*(out.as_ptr() as *const STORAGE_DEVICE_DESCRIPTOR) };
    desc.BusType == BusTypeUsb
}

/// Validate a volume label before passing it to `SetVolumeLabelW`.
/// An empty label is valid and clears the volume's custom label back to the OS default.
pub fn validate_volume_label(new_label: &str) -> Result<String, &'static str> {
    let trimmed = new_label.trim();
    if trimmed.encode_utf16().count() > 32 {
        return Err("Volume label cannot exceed 32 characters.");
    }
    if trimmed.chars().any(|c| {
        c.is_control() || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
    }) {
        return Err("Volume label contains invalid characters.");
    }
    Ok(trimmed.to_string())
}

/// Rename a drive's volume label via `SetVolumeLabelW`.
pub fn set_drive_volume_label(root: &WidePath, new_label: &str) -> Result<(), String> {
    let Some(letter) = drive_letter(root) else {
        return Err("That item is not a drive.".to_string());
    };
    let clean = validate_volume_label(new_label).map_err(str::to_string)?;
    let root_z: Vec<u16> = format!("{letter}:\\\0").encode_utf16().collect();
    let label_z: Vec<u16> = clean.encode_utf16().chain(Some(0)).collect();
    let label_ptr = if clean.is_empty() {
        PCWSTR::null()
    } else {
        PCWSTR(label_z.as_ptr())
    };
    let res = unsafe { SetVolumeLabelW(PCWSTR(root_z.as_ptr()), label_ptr) };
    res.map_err(|e| {
        if e.code() == ERROR_ACCESS_DENIED.to_hresult() {
            format!("Administrator permission is required to rename drive {letter}:.")
        } else {
            format!("Could not rename drive {letter}:: {}", e.message())
        }
    })
}

struct ModuleGuard(HMODULE);
impl Drop for ModuleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = FreeLibrary(self.0);
            }
        }
    }
}

/// Disconnect a mapped network drive (`DRIVE_REMOTE`) via `WNetCancelConnection2W`.
pub fn disconnect_network_drive(root: &WidePath) -> Result<(), String> {
    const CONNECT_UPDATE_PROFILE: u32 = 0x0000_0001;
    const ERROR_OPEN_FILES: u32 = 2401;
    const ERROR_DEVICE_IN_USE: u32 = 2404;

    let Some(letter) = drive_letter(root) else {
        return Err("That item is not a drive.".to_string());
    };
    let root_z: Vec<u16> = format!("{letter}:\\\0").encode_utf16().collect();
    let dtype = unsafe { GetDriveTypeW(PCWSTR(root_z.as_ptr())) };
    if dtype != DRIVE_REMOTE {
        return Err("Only mapped network drives can be disconnected.".to_string());
    }

    type WNetCancelConnection2WFn =
        unsafe extern "system" fn(lpname: PCWSTR, dwflags: u32, fforce: BOOL) -> u32;

    let hmod = unsafe { LoadLibraryW(w!("mpr.dll")) }
        .map_err(|e| format!("Could not load mpr.dll: {}", e.message()))?;
    let _guard = ModuleGuard(hmod);
    let proc = unsafe { GetProcAddress(hmod, s!("WNetCancelConnection2W")) }
        .ok_or_else(|| "WNetCancelConnection2W is unavailable on this system.".to_string())?;
    let cancel_fn: WNetCancelConnection2WFn = unsafe { std::mem::transmute(proc) };

    let local_name: Vec<u16> = format!("{letter}:\0").encode_utf16().collect();
    let rc = unsafe { cancel_fn(PCWSTR(local_name.as_ptr()), CONNECT_UPDATE_PROFILE, BOOL(0)) };
    match rc {
        0 => Ok(()),
        ERROR_OPEN_FILES | ERROR_DEVICE_IN_USE => {
            Err("The network drive is in use. Close files on it and try again.".to_string())
        }
        _ => Err(format!(
            "Windows could not disconnect network drive {letter}: (error {rc})."
        )),
    }
}

/// Convert logical drives into a RawBatch for the `This PC` virtual listing.
/// The name arena keeps `C:\` so navigation stays a path, not a display label.
pub fn drives_to_raw_batch(drives: &[DriveInfo]) -> RawBatch {
    let mut batch = RawBatch {
        name_arena: Vec::new(),
        entries: Vec::with_capacity(drives.len()),
        created_ft: Vec::new(),
        accessed_ft: Vec::new(),
        recycle_meta: None,
    };
    for d in drives {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn drive(
        letter: char,
        drive_type: u32,
        volume: &str,
        free: Option<u64>,
        total: Option<u64>,
        probed_space: bool,
        ejectable: bool,
        is_system: bool,
    ) -> DriveInfo {
        DriveInfo {
            root: WidePath::from_str_lossless(&format!("{letter}:\\")),
            volume_name: volume.to_string(),
            drive_type,
            total_bytes: total,
            free_bytes: free,
            ejectable,
            is_system,
            probed_label: !volume.is_empty(),
            probed_space,
            probed_space_at: probed_space.then(Instant::now),
            probed_bus: ejectable || is_system,
        }
    }

    #[test]
    fn capacity_probe_skips_network_optical_and_floppy_letters() {
        assert!(should_probe_media(DRIVE_FIXED, 'C'));
        assert!(should_probe_media(DRIVE_REMOVABLE, 'E'));
        assert!(!should_probe_media(DRIVE_REMOTE, 'Z'));
        assert!(!should_probe_media(DRIVE_CDROM, 'D'));
        assert!(!should_probe_media(DRIVE_REMOVABLE, 'A'));
        assert!(!should_probe_media(DRIVE_REMOVABLE, 'B'));
        assert!(!should_probe_media(DRIVE_FIXED, 'A'));
    }

    #[test]
    fn format_drive_bytes_matches_explorer_three_significant_digits() {
        const GB: f64 = 1024.0 * 1024.0 * 1024.0;
        const TB: f64 = 1024.0 * GB;
        assert_eq!(format_drive_bytes((695.2 * GB) as u64), "695 GB");
        assert_eq!(format_drive_bytes((1.814 * TB) as u64), "1.81 TB");
        assert_eq!(format_drive_bytes((2.491 * TB) as u64), "2.49 TB");
        assert_eq!(format_drive_bytes((14.52 * TB) as u64), "14.5 TB");
        assert_eq!(format_drive_bytes((660.1 * GB) as u64), "660 GB");
        assert_eq!(format_drive_bytes((12.34 * GB) as u64), "12.3 GB");
    }

    #[test]
    fn this_pc_text_uses_volume_name_and_space_without_replacing_the_path_key() {
        let (name, kind, space) = this_pc_row_text(
            'F',
            DRIVE_REMOVABLE,
            "Elements",
            Some(120 * 1024 * 1024 * 1024),
            Some(1800 * 1024 * 1024 * 1024),
            false,
        );
        assert_eq!(name, "Elements (F:)");
        assert_eq!(kind, "Removable Drive");
        assert!(space.contains("free of"));
        assert!(space.contains("GB"));

        let (icon_name, _, _) = this_pc_row_text(
            'C',
            DRIVE_FIXED,
            "",
            Some(10 * 1024 * 1024 * 1024),
            Some(100 * 1024 * 1024 * 1024),
            true,
        );
        assert!(icon_name.starts_with("Local Disk (C:)"));
        assert!(icon_name.contains("free"));

        let info = drive('C', DRIVE_FIXED, "OS", None, None, false, false, true);
        let batch = drives_to_raw_batch(&[info]);
        let stored = String::from_utf16_lossy(&batch.name_arena);
        assert_eq!(stored, "C:\\");
        assert_eq!(batch.entries[0].reparse_tag, DRIVE_FIXED);
    }

    #[test]
    fn merge_keeps_probed_space_when_a_fast_rescan_arrives() {
        let probed = drive(
            'E',
            DRIVE_REMOVABLE,
            "Elements",
            Some(10),
            Some(20),
            true,
            true,
            false,
        );
        let mut fast = drive('E', DRIVE_REMOVABLE, "", None, None, false, true, false);
        fast.probed_label = false;
        fast.probed_space = false;
        fast.probed_bus = false;
        fast.ejectable = true;
        let merged = merge_drive_lists(&[probed], &[fast]);
        assert_eq!(merged[0].volume_name, "Elements");
        assert_eq!(merged[0].free_bytes, Some(10));
        assert_eq!(merged[0].total_bytes, Some(20));
        assert!(merged[0].ejectable);
    }

    #[test]
    fn merge_drops_ejectable_when_the_letter_changes_drive_type() {
        let prev = drive(
            'E',
            DRIVE_REMOVABLE,
            "Stick",
            Some(1),
            Some(2),
            true,
            true,
            false,
        );
        let fast = drive('E', DRIVE_FIXED, "Data", None, None, false, false, false);
        let merged = merge_drive_lists(&[prev], &[fast]);
        assert!(!merged[0].ejectable);
        assert!(!merged[0].probed_bus);
        assert_eq!(merged[0].volume_name, "Data");
        assert!(merged[0].free_bytes.is_none());
    }

    #[test]
    fn merge_drops_missing_letters_and_never_ejects_the_system_drive() {
        let old_d = drive(
            'D',
            DRIVE_FIXED,
            "Data",
            Some(1),
            Some(2),
            true,
            false,
            false,
        );
        let c = drive('C', DRIVE_FIXED, "OS", Some(3), Some(4), true, true, true);
        let merged = merge_drive_lists(&[old_d, c.clone()], std::slice::from_ref(&c));
        assert_eq!(merged.len(), 1);
        assert!(merged[0].is_system);
        assert!(!eject_allowed(&merged[0]));
        let usb = drive(
            'E',
            DRIVE_FIXED,
            "Passport",
            Some(1),
            Some(2),
            true,
            true,
            false,
        );
        assert!(eject_allowed(&usb));
        let floppy = drive('A', DRIVE_REMOVABLE, "", None, None, false, true, false);
        assert!(!eject_allowed(&floppy));
    }

    #[test]
    fn fixed_system_drive_probe_reports_space_and_refuses_eject() {
        let Some(letter) = system_drive_letter() else {
            return;
        };
        let drives = enumerate_drives();
        let Some(found) = drives.into_iter().find(|d| d.letter() == letter) else {
            return;
        };
        assert!(found.is_system);
        assert!(!eject_allowed(&found));
        let mut probed = found;
        probe_drive_details(&mut probed);
        assert!(probed.probed_space);
        assert!(probed.probed_space_at.is_some());
        assert!(probed.total_bytes.unwrap_or(0) > 0);
        assert!(!probed.ejectable);
        assert!(!eject_allowed(&probed));
    }

    #[test]
    fn drive_space_cache_expires_after_ttl_and_skips_unprobeable_drives() {
        let base = Instant::now();
        assert!(drive_space_cache_expired(&[], base, DRIVE_SPACE_CACHE_TTL));

        let mut c = drive(
            'C',
            DRIVE_FIXED,
            "OS",
            Some(50),
            Some(100),
            true,
            false,
            true,
        );
        c.probed_space_at = Some(base);
        let mut net = drive('Z', DRIVE_REMOTE, "NAS", None, None, true, false, false);
        net.probed_space_at = None;
        let mut cd = drive('D', DRIVE_CDROM, "", None, None, true, false, false);
        cd.probed_space_at = None;
        let mut floppy = drive('A', DRIVE_REMOVABLE, "", None, None, true, false, false);
        floppy.probed_space_at = None;

        let mut drives = vec![c, net, cd, floppy];
        assert!(!drive_space_cache_expired(
            &drives,
            base + Duration::from_secs(9),
            DRIVE_SPACE_CACHE_TTL
        ));
        assert!(drive_space_cache_expired(
            &drives,
            base + DRIVE_SPACE_CACHE_TTL,
            DRIVE_SPACE_CACHE_TTL
        ));

        invalidate_drive_space_cache(&mut drives);
        assert_eq!(drives[0].free_bytes, Some(50));
        assert_eq!(drives[0].total_bytes, Some(100));
        assert!(drive_space_cache_expired(
            &drives,
            base,
            DRIVE_SPACE_CACHE_TTL
        ));
    }

    #[test]
    fn merge_preserves_probed_space_timestamp_on_fast_rescan_and_updates_on_fresh_probe() {
        let probed_at = Instant::now();
        let mut prev = drive(
            'C',
            DRIVE_FIXED,
            "OS",
            Some(500),
            Some(1000),
            true,
            false,
            true,
        );
        prev.probed_space_at = Some(probed_at);

        let mut fast = drive('C', DRIVE_FIXED, "OS", None, None, false, false, true);
        fast.probed_space_at = None;

        let after_fast = merge_drive_lists(&[prev], &[fast]);
        assert_eq!(after_fast[0].free_bytes, Some(500));
        assert_eq!(after_fast[0].total_bytes, Some(1000));
        assert_eq!(after_fast[0].probed_space_at, Some(probed_at));

        let fresh_at = probed_at + Duration::from_secs(20);
        let mut fresh = drive(
            'C',
            DRIVE_FIXED,
            "OS",
            Some(420),
            Some(1000),
            true,
            false,
            true,
        );
        fresh.probed_space_at = Some(fresh_at);

        let after_fresh = merge_drive_lists(&after_fast, &[fresh]);
        assert_eq!(after_fresh[0].free_bytes, Some(420));
        assert_eq!(after_fresh[0].total_bytes, Some(1000));
        assert_eq!(after_fresh[0].probed_space_at, Some(fresh_at));
    }

    #[test]
    fn optical_drive_is_ejectable_and_label_disconnect_guards_work() {
        let mut cd = drive('D', DRIVE_CDROM, "", None, None, false, false, false);
        probe_drive_details(&mut cd);
        assert!(cd.probed_label);
        assert!(cd.probed_space);
        assert!(cd.probed_bus);
        assert!(cd.ejectable);
        assert!(eject_allowed(&cd));

        assert_eq!(
            validate_volume_label("  Media Drive  ").unwrap(),
            "Media Drive"
        );
        assert_eq!(validate_volume_label("").unwrap(), "");
        assert!(validate_volume_label("Bad:Name").is_err());
        assert!(validate_volume_label("Bad\\Slash").is_err());
        assert!(validate_volume_label(&"A".repeat(33)).is_err());

        let not_a_drive = WidePath::from_str_lossless(r"\\server\share");
        assert!(set_drive_volume_label(&not_a_drive, "Label").is_err());
        assert!(disconnect_network_drive(&not_a_drive).is_err());
        if let Some(sys) = system_drive_letter() {
            let sys_root = WidePath::from_str_lossless(&format!("{sys}:\\"));
            let err = disconnect_network_drive(&sys_root).unwrap_err();
            assert!(err.contains("network drives"));
        }
    }
}
