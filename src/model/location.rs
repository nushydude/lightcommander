use std::ffi::{OsString, c_void};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use windows::Win32::Foundation::{ERROR_SUCCESS, FreeLibrary};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegEnumKeyExW,
    RegOpenKeyExW, RegQueryValueExW,
};
use windows::core::{PCSTR, PCWSTR};

/// Lossless Windows UTF-16 path without trailing NUL.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WidePath(pub Vec<u16>);

impl WidePath {
    pub fn from_os_str(s: &std::ffi::OsStr) -> Self {
        let mut v: Vec<u16> = s.encode_wide().collect();
        while v.last() == Some(&0) {
            v.pop();
        }
        Self(normalize_separators_and_trailing(v))
    }

    pub fn from_str_lossless(s: &str) -> Self {
        let v: Vec<u16> = s.encode_utf16().collect();
        Self(normalize_separators_and_trailing(v))
    }

    pub fn from_slice(s: &[u16]) -> Self {
        Self(normalize_separators_and_trailing(s.to_vec()))
    }

    pub fn as_slice(&self) -> &[u16] {
        &self.0
    }

    pub fn to_os_string(&self) -> OsString {
        OsString::from_wide(&self.0)
    }

    pub fn to_string_lossy(&self) -> String {
        String::from_utf16_lossy(&self.0)
    }

    /// Null-terminated UTF-16 buffer suitable for Win32 PCWSTR.
    pub fn to_wide_z(&self) -> Vec<u16> {
        let mut v = Vec::with_capacity(self.0.len() + 1);
        v.extend_from_slice(&self.0);
        v.push(0);
        v
    }

    /// Convert to extended-length Win32 path (`\\?\...` or `\\?\UNC\...`) if needed or for safe I/O.
    pub fn to_extended_wide_z(&self) -> Vec<u16> {
        let s = &self.0;
        let has_ext = s.len() >= 4
            && s[0] == b'\\' as u16
            && s[1] == b'\\' as u16
            && s[2] == b'?' as u16
            && s[3] == b'\\' as u16;
        if has_ext {
            return self.to_wide_z();
        }
        if s.len() >= 2 && s[0] == b'\\' as u16 && s[1] == b'\\' as u16 {
            // UNC: \\server\share -> \\?\UNC\server\share
            let prefix: [u16; 8] = [
                b'\\' as u16,
                b'\\' as u16,
                b'?' as u16,
                b'\\' as u16,
                b'U' as u16,
                b'N' as u16,
                b'C' as u16,
                b'\\' as u16,
            ];
            let mut out = Vec::with_capacity(prefix.len() + s.len() - 2 + 1);
            out.extend_from_slice(&prefix);
            out.extend_from_slice(&s[2..]);
            out.push(0);
            out
        } else if s.len() >= 2 && s[1] == b':' as u16 {
            // Drive path: C:\... -> \\?\C:\...
            let prefix: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
            let mut out = Vec::with_capacity(prefix.len() + s.len() + 1);
            out.extend_from_slice(&prefix);
            out.extend_from_slice(s);
            out.push(0);
            out
        } else {
            self.to_wide_z()
        }
    }

    pub fn join_child_z(&self, child: &[u16]) -> Vec<u16> {
        let need_slash = self.0.last() != Some(&(b'\\' as u16));
        let mut out = Vec::with_capacity(self.0.len() + usize::from(need_slash) + child.len() + 1);
        out.extend_from_slice(&self.0);
        if need_slash {
            out.push(b'\\' as u16);
        }
        out.extend_from_slice(child);
        out.push(0);
        out
    }

    pub fn join_child(&self, child: &[u16]) -> Self {
        let need_slash = self.0.last() != Some(&(b'\\' as u16));
        let mut out = Vec::with_capacity(self.0.len() + usize::from(need_slash) + child.len());
        out.extend_from_slice(&self.0);
        if need_slash {
            out.push(b'\\' as u16);
        }
        out.extend_from_slice(child);
        Self(normalize_separators_and_trailing(out))
    }

    pub fn is_unc(&self) -> bool {
        self.0.len() >= 2 && self.0[0] == b'\\' as u16 && self.0[1] == b'\\' as u16
    }

    pub fn is_drive_root(&self) -> bool {
        self.0.len() == 3
            && self.0[0] < 128
            && (self.0[0] as u8).is_ascii_alphabetic()
            && self.0[1] == b':' as u16
            && self.0[2] == b'\\' as u16
    }

    pub fn is_unc_server_root(&self) -> bool {
        if !self.is_unc() {
            return false;
        }
        let rest = &self.0[2..];
        !rest.is_empty() && !rest.contains(&(b'\\' as u16))
    }

    pub fn is_wsl_root(&self) -> bool {
        if !self.is_unc_server_root() {
            return false;
        }
        let server = String::from_utf16_lossy(&self.0[2..]);
        is_wsl_server(&server)
    }

    pub fn is_unc_share_root(&self) -> bool {
        if !self.is_unc() {
            return false;
        }
        let rest = &self.0[2..];
        let mut slashes = 0;
        for &c in rest {
            if c == b'\\' as u16 {
                slashes += 1;
            }
        }
        slashes == 1 && !rest.ends_with(&[b'\\' as u16])
    }

    pub fn is_root(&self) -> bool {
        self.is_drive_root() || self.is_unc_server_root()
    }

    pub fn parent(&self) -> Option<Self> {
        if self.is_root() || self.0.is_empty() {
            return None;
        }
        let slash = b'\\' as u16;
        let idx = self.0.iter().rposition(|&c| c == slash)?;
        if idx == 2 && self.0.len() > 3 && self.0[1] == b':' as u16 {
            return Some(Self(self.0[..3].to_vec()));
        }
        if idx < 2 && self.is_unc() {
            return None;
        }
        let parent_slice = &self.0[..idx];
        Some(Self(parent_slice.to_vec()))
    }

    pub fn file_name_u16(&self) -> &[u16] {
        if self.is_drive_root() {
            return &self.0;
        }
        let slash = b'\\' as u16;
        match self.0.iter().rposition(|&c| c == slash) {
            Some(idx) => &self.0[idx + 1..],
            None => &self.0,
        }
    }

    pub fn display_name(&self) -> String {
        if self.is_drive_root() {
            let letter = (self.0[0] as u8 as char).to_ascii_uppercase();
            return format!("{letter}:");
        }
        if self.is_unc_server_root() {
            return self.to_string_lossy();
        }
        String::from_utf16_lossy(self.file_name_u16())
    }

    /// Returns true if `self` equals `other` or is a descendant of `other` (case-insensitive ASCII/UTF-16).
    pub fn is_same_or_descendant_of(&self, other: &Self) -> bool {
        let a = &self.0;
        let b = &other.0;
        if a.len() < b.len() {
            return false;
        }
        if !eq_ignore_ascii_case_u16(&a[..b.len()], b) {
            return false;
        }
        if a.len() == b.len() {
            return true;
        }
        b.last() == Some(&(b'\\' as u16)) || a[b.len()] == b'\\' as u16
    }

    /// Breadcrumb segments from root down to `self` (excluding This PC).
    pub fn segments(&self) -> Vec<(String, WidePath)> {
        let mut out = Vec::new();
        let mut cur = Some(self.clone());
        while let Some(p) = cur {
            let label = if p.is_drive_root() {
                let letter = (p.0[0] as u8 as char).to_ascii_uppercase();
                format!("({letter}:)")
            } else {
                p.display_name()
            };
            let parent = p.parent();
            out.push((label, p));
            cur = parent;
        }
        out.reverse();
        out
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Location {
    ThisPc,
    RecycleBin,
    FsPath(WidePath),
    Archive { archive: WidePath, inner: String },
}

impl Location {
    pub fn title_name(&self) -> String {
        match self {
            Location::ThisPc => "This PC".to_string(),
            Location::RecycleBin => "Recycle Bin".to_string(),
            Location::FsPath(p) => p.display_name(),
            Location::Archive { archive, inner } => {
                let norm = crate::fs::archive::normalize_inner_dir(inner);
                if norm.is_empty() {
                    archive.display_name()
                } else {
                    norm.rsplit('/').next().unwrap_or(&norm).to_string()
                }
            }
        }
    }

    pub fn edit_string(&self) -> String {
        match self {
            Location::ThisPc => "This PC".to_string(),
            Location::RecycleBin => "Recycle Bin".to_string(),
            Location::FsPath(p) => p.to_string_lossy(),
            Location::Archive { archive, inner } => {
                let norm = crate::fs::archive::normalize_inner_dir(inner);
                if norm.is_empty() {
                    archive.to_string_lossy()
                } else {
                    format!("{}\\{}", archive.to_string_lossy(), norm.replace('/', "\\"))
                }
            }
        }
    }

    pub fn parent(&self) -> Option<Location> {
        match self {
            Location::ThisPc | Location::RecycleBin => None,
            Location::FsPath(p) => match p.parent() {
                Some(parent) => Some(Location::FsPath(parent)),
                None => Some(Location::ThisPc),
            },
            Location::Archive { archive, inner } => {
                if let Some(parent_inner) = crate::fs::archive::parent_inner_dir(inner) {
                    Some(Location::Archive {
                        archive: archive.clone(),
                        inner: parent_inner,
                    })
                } else {
                    Some(match archive.parent() {
                        Some(parent) => Location::FsPath(parent),
                        None => Location::ThisPc,
                    })
                }
            }
        }
    }

    pub fn as_fs_path(&self) -> Option<&WidePath> {
        match self {
            Location::FsPath(p) => Some(p),
            Location::ThisPc | Location::RecycleBin | Location::Archive { .. } => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddressParseError {
    Empty,
    UnsupportedSchemeOrDevice(&'static str),
    AlternateDataStream,
    #[allow(dead_code)]
    EnvironmentExpansionUnsupported,
    InvalidRelativeWithoutBase,
    InvalidPathSyntax,
}

impl AddressParseError {
    pub fn user_message(&self) -> &'static str {
        match self {
            Self::Empty => "Enter a folder or file path.",
            Self::UnsupportedSchemeOrDevice(msg) => msg,
            Self::AlternateDataStream => "Alternate data streams are not supported.",
            Self::EnvironmentExpansionUnsupported => {
                "Environment variable expressions are not expanded. Enter an explicit path."
            }
            Self::InvalidRelativeWithoutBase => {
                "Relative paths require a committed filesystem folder."
            }
            Self::InvalidPathSyntax => {
                "The entered path is not a valid Windows folder or file path."
            }
        }
    }
}

/// Parse user-entered address bar text strictly per SPEC §3 ("Address entry").
pub fn parse_address_input(
    raw: &str,
    committed_base: Option<&Location>,
) -> Result<Location, AddressParseError> {
    let mut trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AddressParseError::Empty);
    }
    // Accept one surrounding quote pair
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed = &trimmed[1..trimmed.len() - 1];
        if trimmed.is_empty() {
            return Err(AddressParseError::Empty);
        }
    }
    // Reject additional embedded quotes
    if trimmed.contains('"') {
        return Err(AddressParseError::InvalidPathSyntax);
    }
    // Expand %ENV% path variables safely (pure string lookup, never shell/command execution)
    let expanded_owned;
    let trimmed = if trimmed.contains('%') {
        expanded_owned = expand_env_vars(trimmed);
        let t = expanded_owned.trim();
        if t.is_empty() {
            return Err(AddressParseError::Empty);
        }
        t
    } else {
        trimmed
    };

    if trimmed.eq_ignore_ascii_case("This PC") {
        return Ok(Location::ThisPc);
    }
    if trimmed.eq_ignore_ascii_case("Recycle Bin") {
        return Ok(Location::RecycleBin);
    }
    // Reject device namespaces \\.\, \\?\, \??\
    if trimmed.starts_with(r"\\.\")
        || trimmed.starts_with("//./")
        || trimmed.starts_with(r"\\?\")
        || trimmed.starts_with(r"\??\")
    {
        return Err(AddressParseError::UnsupportedSchemeOrDevice(
            "Device and raw namespace paths are not supported.",
        ));
    }
    // Reject URLs / shell schemes (e.g. http:, https:, file:, shell:, ms-settings:, cmd:)
    if let Some(colon_idx) = trimmed.find(':') {
        let bytes = trimmed.as_bytes();
        let is_drive = colon_idx == 1 && bytes[0].is_ascii_alphabetic();
        if !is_drive {
            if colon_idx > 1
                && bytes[..colon_idx]
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || *b == b'+' || *b == b'-' || *b == b'.')
            {
                return Err(AddressParseError::UnsupportedSchemeOrDevice(
                    "URLs and Shell URI commands are not supported here.",
                ));
            }
            return Err(AddressParseError::AlternateDataStream);
        }
        // Check for secondary colons (alternate data streams)
        if trimmed[2..].contains(':') {
            return Err(AddressParseError::AlternateDataStream);
        }
    }

    let normalized = trimmed.replace('/', "\\");

    // Check UNC: \\server or \\server\share... (including \\wsl.localhost and \\wsl$)
    if let Some(rest) = normalized.strip_prefix(r"\\") {
        let parts: Vec<&str> = rest.split('\\').filter(|s| !s.is_empty()).collect();
        if parts.is_empty() || parts[0] == "." || parts[0] == ".." {
            return Err(AddressParseError::InvalidPathSyntax);
        }
        if parts.len() == 1 {
            return Ok(Location::FsPath(WidePath::from_str_lossless(&format!(
                r"\\{}",
                parts[0]
            ))));
        }
        let resolved = resolve_dots_unc(parts[0], parts[1], &parts[2..])?;
        let wp = WidePath::from_str_lossless(&resolved);
        return Ok(split_archive_inner_path(&wp)
            .map(|(archive, inner)| Location::Archive { archive, inner })
            .unwrap_or(Location::FsPath(wp)));
    }

    // Check drive-qualified absolute path: C:\... or C:
    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        if bytes.len() > 2 && bytes[2] != b'\\' {
            // Drive-relative paths like C:foo are ambiguous; reject cleanly
            return Err(AddressParseError::InvalidPathSyntax);
        }
        let drive = (bytes[0] as char).to_ascii_uppercase();
        let rest = if normalized.len() > 3 {
            &normalized[3..]
        } else {
            ""
        };
        let resolved = resolve_dots_drive(drive, rest)?;
        let wp = WidePath::from_str_lossless(&resolved);
        return Ok(split_archive_inner_path(&wp)
            .map(|(archive, inner)| Location::Archive { archive, inner })
            .unwrap_or(Location::FsPath(wp)));
    }

    // Reject single leading backslash (drive-relative root)
    if normalized.starts_with('\\') {
        return Err(AddressParseError::InvalidPathSyntax);
    }

    // Relative path against committed folder
    let Some(Location::FsPath(base)) = committed_base else {
        return Err(AddressParseError::InvalidRelativeWithoutBase);
    };
    let joined = resolve_relative_against_base(base, &normalized)?;
    Ok(split_archive_inner_path(&joined)
        .map(|(archive, inner)| Location::Archive { archive, inner })
        .unwrap_or(Location::FsPath(joined)))
}

/// Expand Windows `%VAR%` environment variables using pure process environment lookup.
/// Unset variables are preserved verbatim (matching `ExpandEnvironmentStringsW`).
pub fn expand_env_vars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(rel_end) = input[i + 1..].find('%')
        {
            let end = i + 1 + rel_end;
            let var_name = &input[i + 1..end];
            if !var_name.is_empty()
                && var_name.bytes().all(|b| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b'_' | b'(' | b')' | b'-' | b'.' | b' ')
                })
                && let Ok(val) = std::env::var(var_name)
            {
                out.push_str(&val);
                i = end + 1;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// If `path` traverses into an archive subfolder (e.g. `C:\Temp\bundle.zip\docs\sub`),
/// splits it into `(archive_path, normalized_inner_dir)`.
pub fn split_archive_inner_path(path: &WidePath) -> Option<(WidePath, String)> {
    let raw = path.to_string_lossy();
    let (prefix, tail) = if let Some(rest) = raw.strip_prefix(r"\\") {
        let mut iter = rest.splitn(3, '\\');
        let srv = iter.next()?;
        let share = iter.next()?;
        let tail = iter.next()?;
        (format!(r"\\{srv}\{share}"), tail)
    } else if raw.len() > 3 && raw.as_bytes()[1] == b':' && raw.as_bytes()[2] == b'\\' {
        (raw[..2].to_string(), &raw[3..])
    } else {
        return None;
    };

    let segs: Vec<&str> = tail.split('\\').filter(|s| !s.is_empty()).collect();
    if segs.len() < 2 {
        return None;
    }

    for i in 0..segs.len() - 1 {
        if has_supported_archive_ext(segs[i]) {
            let archive_str = format!(r"{prefix}\{}", segs[..=i].join(r"\"));
            let inner = segs[i + 1..].join("/");
            return Some((WidePath::from_str_lossless(&archive_str), inner));
        }
    }
    None
}

fn has_supported_archive_ext(segment: &str) -> bool {
    let lower = segment.to_ascii_lowercase();
    lower.ends_with(".zip")
        || lower.ends_with(".7z")
        || lower.ends_with(".tar.gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".tar")
}

pub fn is_wsl_server(server_name: &str) -> bool {
    server_name.eq_ignore_ascii_case("wsl.localhost") || server_name.eq_ignore_ascii_case("wsl$")
}

/// Enumerate visible shares on a bare UNC server (`\\server`) or installed WSL distributions
/// on `\\wsl.localhost` / `\\wsl$`.
pub fn enumerate_unc_server_shares(
    server: &WidePath,
    show_hidden: bool,
) -> Result<Vec<String>, String> {
    if !server.is_unc_server_root() {
        return Err("Not a UNC server root.".to_string());
    }
    let server_name = String::from_utf16_lossy(&server.as_slice()[2..]);
    if is_wsl_server(&server_name) {
        return enumerate_wsl_distros();
    }
    enumerate_smb_shares(server, show_hidden)
}

fn enumerate_wsl_distros() -> Result<Vec<String>, String> {
    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Lxss\0"
        .encode_utf16()
        .collect();
    let val_name: Vec<u16> = "DistributionName\0".encode_utf16().collect();
    let mut hkey = HKEY::default();
    let open_status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
    };
    if open_status != ERROR_SUCCESS {
        return Ok(Vec::new());
    }

    let mut distros = Vec::new();
    let mut index = 0u32;
    let mut name_buf = [0u16; 256];
    loop {
        let mut name_len = name_buf.len() as u32;
        let enum_status = unsafe {
            RegEnumKeyExW(
                hkey,
                index,
                Some(windows::core::PWSTR(name_buf.as_mut_ptr())),
                &mut name_len,
                None,
                None,
                None,
                None,
            )
        };
        if enum_status != ERROR_SUCCESS {
            break;
        }
        index += 1;

        let mut child_key = HKEY::default();
        if unsafe {
            RegOpenKeyExW(
                hkey,
                PCWSTR(name_buf.as_ptr()),
                Some(0),
                KEY_READ,
                &mut child_key,
            )
        } == ERROR_SUCCESS
        {
            let mut reg_type = REG_VALUE_TYPE(0);
            let mut data_buf = [0u16; 256];
            let mut data_bytes = (data_buf.len() * 2) as u32;
            if unsafe {
                RegQueryValueExW(
                    child_key,
                    PCWSTR(val_name.as_ptr()),
                    None,
                    Some(&mut reg_type),
                    Some(data_buf.as_mut_ptr() as *mut u8),
                    Some(&mut data_bytes),
                )
            } == ERROR_SUCCESS
                && reg_type == REG_SZ
            {
                let u16_len = (data_bytes as usize / 2).min(data_buf.len());
                let slice = &data_buf[..u16_len];
                let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
                let distro = String::from_utf16_lossy(&slice[..end]);
                if !distro.is_empty() {
                    distros.push(distro);
                }
            }
            unsafe {
                let _ = RegCloseKey(child_key);
            }
        }
    }
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    distros.sort_by_key(|s| s.to_ascii_lowercase());
    distros.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    Ok(distros)
}

#[repr(C)]
struct ShareInfo1 {
    shi1_netname: *const u16,
    shi1_type: u32,
    shi1_remark: *const u16,
}

type NetShareEnumFn = unsafe extern "system" fn(
    servername: *const u16,
    level: u32,
    bufptr: *mut *mut u8,
    prefmaxlen: u32,
    entriesread: *mut u32,
    totalentries: *mut u32,
    resume_handle: *mut u32,
) -> u32;

type NetApiBufferFreeFn = unsafe extern "system" fn(buffer: *mut c_void) -> u32;

fn enumerate_smb_shares(server: &WidePath, show_hidden: bool) -> Result<Vec<String>, String> {
    const STYPE_DISKTREE: u32 = 0;
    const STYPE_SPECIAL: u32 = 0x8000_0000;
    const STYPE_MASK: u32 = 0x0FFF_FFFF;
    const MAX_PREFERRED_LENGTH: u32 = u32::MAX;
    const ERROR_MORE_DATA_U32: u32 = 234;

    let dll_name: Vec<u16> = "netapi32.dll\0".encode_utf16().collect();
    let module = unsafe { LoadLibraryW(PCWSTR(dll_name.as_ptr())) }
        .map_err(|e| format!("Failed to load netapi32.dll: {e}"))?;

    struct LibGuard(windows::Win32::Foundation::HMODULE);
    impl Drop for LibGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = FreeLibrary(self.0);
            }
        }
    }
    let _guard = LibGuard(module);

    let enum_proc = unsafe { GetProcAddress(module, PCSTR(c"NetShareEnum".as_ptr() as *const u8)) }
        .ok_or_else(|| "NetShareEnum unavailable.".to_string())?;
    let free_proc =
        unsafe { GetProcAddress(module, PCSTR(c"NetApiBufferFree".as_ptr() as *const u8)) }
            .ok_or_else(|| "NetApiBufferFree unavailable.".to_string())?;

    let net_share_enum: NetShareEnumFn = unsafe {
        std::mem::transmute::<unsafe extern "system" fn() -> isize, NetShareEnumFn>(enum_proc)
    };
    let net_api_buffer_free: NetApiBufferFreeFn = unsafe {
        std::mem::transmute::<unsafe extern "system" fn() -> isize, NetApiBufferFreeFn>(free_proc)
    };

    let server_z = server.to_wide_z();
    let mut shares = Vec::new();
    let mut resume_handle = 0u32;

    loop {
        let mut buf: *mut u8 = std::ptr::null_mut();
        let mut entries_read = 0u32;
        let mut total_entries = 0u32;
        let status = unsafe {
            net_share_enum(
                server_z.as_ptr(),
                1,
                &mut buf,
                MAX_PREFERRED_LENGTH,
                &mut entries_read,
                &mut total_entries,
                &mut resume_handle,
            )
        };
        if !buf.is_null() {
            if status == 0 || status == ERROR_MORE_DATA_U32 {
                let slice = unsafe {
                    std::slice::from_raw_parts(buf as *const ShareInfo1, entries_read as usize)
                };
                for entry in slice {
                    if entry.shi1_netname.is_null() {
                        continue;
                    }
                    if (entry.shi1_type & STYPE_MASK) != STYPE_DISKTREE {
                        continue;
                    }
                    let mut len = 0usize;
                    unsafe {
                        while *entry.shi1_netname.add(len) != 0 && len < 512 {
                            len += 1;
                        }
                    }
                    let name = String::from_utf16_lossy(unsafe {
                        std::slice::from_raw_parts(entry.shi1_netname, len)
                    });
                    if name.is_empty() {
                        continue;
                    }
                    let is_hidden_share =
                        (entry.shi1_type & STYPE_SPECIAL) != 0 || name.ends_with('$');
                    if !is_hidden_share || show_hidden {
                        shares.push(name);
                    }
                }
            }
            unsafe {
                let _ = net_api_buffer_free(buf as *mut c_void);
            }
        }
        if status == ERROR_MORE_DATA_U32 {
            continue;
        }
        if status != 0 {
            return Err(format!(
                "Could not enumerate shares (Windows error {status})."
            ));
        }
        break;
    }

    shares.sort_by_key(|s| s.to_ascii_lowercase());
    Ok(shares)
}

fn resolve_dots_drive(drive: char, rest: &str) -> Result<String, AddressParseError> {
    let mut stack: Vec<&str> = Vec::new();
    for seg in rest.split('\\') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            stack.pop();
            continue;
        }
        stack.push(seg);
    }
    if stack.is_empty() {
        Ok(format!("{drive}:\\"))
    } else {
        Ok(format!("{drive}:\\{}", stack.join("\\")))
    }
}

fn resolve_dots_unc(server: &str, share: &str, tail: &[&str]) -> Result<String, AddressParseError> {
    if server == "." || server == ".." || share == "." || share == ".." {
        return Err(AddressParseError::InvalidPathSyntax);
    }
    let mut stack: Vec<&str> = Vec::new();
    for &seg in tail {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            stack.pop();
            continue;
        }
        stack.push(seg);
    }
    if stack.is_empty() {
        Ok(format!(r"\\{server}\{share}"))
    } else {
        Ok(format!(r"\\{server}\{share}\{}", stack.join("\\")))
    }
}

fn resolve_relative_against_base(
    base: &WidePath,
    rel: &str,
) -> Result<WidePath, AddressParseError> {
    let base_str = base.to_string_lossy();
    let combined = if base_str.ends_with('\\') {
        format!("{base_str}{rel}")
    } else {
        format!("{base_str}\\{rel}")
    };
    if let Some(rest) = combined.strip_prefix(r"\\") {
        let parts: Vec<&str> = rest.split('\\').filter(|s| !s.is_empty()).collect();
        if parts.len() < 2 {
            return Err(AddressParseError::InvalidPathSyntax);
        }
        let resolved = resolve_dots_unc(parts[0], parts[1], &parts[2..])?;
        Ok(WidePath::from_str_lossless(&resolved))
    } else {
        let b = combined.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            let drive = (b[0] as char).to_ascii_uppercase();
            let rest = if combined.len() > 3 {
                &combined[3..]
            } else {
                ""
            };
            let resolved = resolve_dots_drive(drive, rest)?;
            Ok(WidePath::from_str_lossless(&resolved))
        } else {
            Err(AddressParseError::InvalidPathSyntax)
        }
    }
}

pub fn resolve_cli_path(arg: &str, cwd: &Path) -> Result<WidePath, AddressParseError> {
    let cwd_wp = WidePath::from_os_str(cwd.as_os_str());
    let cwd_loc = Location::FsPath(cwd_wp);
    match parse_address_input(arg, Some(&cwd_loc))? {
        Location::FsPath(wp) => Ok(wp),
        Location::ThisPc | Location::RecycleBin | Location::Archive { .. } => {
            Err(AddressParseError::InvalidPathSyntax)
        }
    }
}

fn normalize_separators_and_trailing(mut v: Vec<u16>) -> Vec<u16> {
    let fwd = b'/' as u16;
    let bwd = b'\\' as u16;
    for ch in &mut v {
        if *ch == fwd {
            *ch = bwd;
        }
    }
    // Strip extended-length prefix for logical representation if user passed \\?\C:\...
    if v.len() >= 4 && v[0] == bwd && v[1] == bwd && v[2] == b'?' as u16 && v[3] == bwd {
        if v.len() >= 8
            && (v[4] == b'U' as u16 || v[4] == b'u' as u16)
            && (v[5] == b'N' as u16 || v[5] == b'n' as u16)
            && (v[6] == b'C' as u16 || v[6] == b'c' as u16)
            && v[7] == bwd
        {
            let mut unc = vec![bwd, bwd];
            unc.extend_from_slice(&v[8..]);
            v = unc;
        } else if v.len() >= 6 && v[5] == b':' as u16 {
            v = v[4..].to_vec();
        }
    }
    // Uppercase ASCII drive letter
    if v.len() >= 2 && v[0] < 128 && v[1] == b':' as u16 {
        let b = v[0] as u8;
        if b.is_ascii_lowercase() {
            v[0] = b.to_ascii_uppercase() as u16;
        }
    }
    // Strip trailing backslashes except for drive root `C:\`
    while v.len() > 3 && v.last() == Some(&bwd) {
        v.pop();
    }
    // Ensure drive bare `C:` becomes `C:\`
    if v.len() == 2 && v[1] == b':' as u16 {
        v.push(bwd);
    }
    v
}

/// Case-insensitive equality the way NTFS compares names, so `Ärger` equals `ärger`.
pub fn eq_ordinal_ignore_case(a: &[u16], b: &[u16]) -> bool {
    use windows::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
    // The API rejects empty slices, which have no valid pointer.
    a.len() == b.len()
        && (a.is_empty() || unsafe { CompareStringOrdinal(a, b, true) } == CSTR_EQUAL)
}

pub fn eq_ignore_ascii_case_u16(a: &[u16], b: &[u16]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b.iter()).all(|(&x, &y)| {
        if x < 128 && y < 128 {
            (x as u8).eq_ignore_ascii_case(&(y as u8))
        } else {
            x == y
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_valid_and_relative_paths() {
        let base = Location::FsPath(WidePath::from_str_lossless(r"C:\Users\Alex\Projects"));
        assert_eq!(
            parse_address_input(r#"  "C:\Users\Alex\Documents"  "#, Some(&base)),
            Ok(Location::FsPath(WidePath::from_str_lossless(
                r"C:\Users\Alex\Documents"
            )))
        );
        assert_eq!(
            parse_address_input(r"..\Downloads", Some(&base)),
            Ok(Location::FsPath(WidePath::from_str_lossless(
                r"C:\Users\Alex\Downloads"
            )))
        );
        assert_eq!(
            parse_address_input(r"\\server\share\sub\..\leaf", Some(&base)),
            Ok(Location::FsPath(WidePath::from_str_lossless(
                r"\\server\share\leaf"
            )))
        );
        assert_eq!(
            parse_address_input("This PC", Some(&base)),
            Ok(Location::ThisPc)
        );
        assert_eq!(
            parse_address_input("Recycle Bin", Some(&base)),
            Ok(Location::RecycleBin)
        );
        assert_eq!(
            parse_address_input("recycle bin", Some(&base)),
            Ok(Location::RecycleBin)
        );
    }

    #[test]
    fn reject_urls_ads_and_devices_and_expand_env_archive_and_unc_roots() {
        let base = Location::FsPath(WidePath::from_str_lossless(r"C:\Temp"));
        assert!(parse_address_input("https://example.com", Some(&base)).is_err());
        assert!(parse_address_input("shell:AppsFolder", Some(&base)).is_err());
        assert!(parse_address_input(r"\\.\PhysicalDrive0", Some(&base)).is_err());
        assert!(parse_address_input(r"C:\Temp\file.txt:stream", Some(&base)).is_err());

        // %ENV% expansion
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let expected = Location::FsPath(WidePath::from_str_lossless(&format!(
                r"{profile}\Downloads"
            )));
            assert_eq!(
                parse_address_input(r"%USERPROFILE%\Downloads", Some(&base)),
                Ok(expected)
            );
        }

        // Archive subfolder round-trip
        assert_eq!(
            parse_address_input(r"C:\Temp\bundle.zip\docs\sub", Some(&base)),
            Ok(Location::Archive {
                archive: WidePath::from_str_lossless(r"C:\Temp\bundle.zip"),
                inner: "docs/sub".to_string(),
            })
        );
        assert_eq!(
            parse_address_input(r"C:\Temp\pkg.tar.gz\src\lib", Some(&base)),
            Ok(Location::Archive {
                archive: WidePath::from_str_lossless(r"C:\Temp\pkg.tar.gz"),
                inner: "src/lib".to_string(),
            })
        );

        // Bare UNC server & WSL roots
        assert_eq!(
            parse_address_input(r"\\fileserver", Some(&base)),
            Ok(Location::FsPath(WidePath::from_str_lossless(
                r"\\fileserver"
            )))
        );
        let wsl = WidePath::from_str_lossless(r"\\wsl.localhost");
        assert!(wsl.is_unc_server_root());
        assert!(wsl.is_wsl_root());
        assert_eq!(
            parse_address_input(r"\\wsl.localhost", Some(&base)),
            Ok(Location::FsPath(wsl))
        );
        assert_eq!(
            WidePath::from_str_lossless(r"\\fileserver\share").parent(),
            Some(WidePath::from_str_lossless(r"\\fileserver"))
        );
    }

    #[test]
    fn archive_location_title_edit_and_parent_chain() {
        let arch = WidePath::from_str_lossless(r"C:\Temp\bundle.zip");
        let deep = Location::Archive {
            archive: arch.clone(),
            inner: "docs/nested".to_string(),
        };
        assert_eq!(deep.title_name(), "nested");
        assert_eq!(deep.edit_string(), r"C:\Temp\bundle.zip\docs\nested");
        assert!(deep.as_fs_path().is_none());

        let docs = deep.parent().expect("docs parent");
        assert_eq!(
            docs,
            Location::Archive {
                archive: arch.clone(),
                inner: "docs".to_string(),
            }
        );
        assert_eq!(docs.title_name(), "docs");

        let arch_root = docs.parent().expect("archive root");
        assert_eq!(
            arch_root,
            Location::Archive {
                archive: arch,
                inner: String::new(),
            }
        );
        assert_eq!(arch_root.title_name(), "bundle.zip");
        assert_eq!(arch_root.edit_string(), r"C:\Temp\bundle.zip");
        assert_eq!(
            arch_root.parent(),
            Some(Location::FsPath(WidePath::from_str_lossless(r"C:\Temp")))
        );
    }
}
