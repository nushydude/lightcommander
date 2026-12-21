use crate::model::location::WidePath;
use crate::settings::EverythingMode;
use crate::shell::everything::quote_win32_arg;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ, REG_VALUE_TYPE, RRF_RT_REG_SZ,
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
};
use windows::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};
use windows::core::{PCWSTR, PWSTR};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompanionApp {
    LightPad,
    LightFrame,
}

impl CompanionApp {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::LightPad => "LightPad",
            Self::LightFrame => "LightFrame",
        }
    }
}

/// Image formats supported by LightFrame (`supported-image-extensions.json`).
const LIGHTFRAME_IMAGE_EXTS: &[&str] = &[
    "jpg", "jpeg", "png", "webp", "gif", "bmp", "tiff", "tif", "heic", "heif", "avif", "jxl",
    "svg", "dng", "cr2", "cr3", "nef", "nrw", "arw", "srf", "sr2", "raf", "orf", "rw2", "pef",
    "srw",
];

/// Text and source formats handled natively by LightPad (`FILE_TYPES` + common developer text files).
const LIGHTPAD_TEXT_EXTS: &[&str] = &[
    "txt",
    "log",
    "ini",
    "cfg",
    "conf",
    "env",
    "csv",
    "md",
    "markdown",
    "json",
    "jsonc",
    "xml",
    "html",
    "htm",
    "css",
    "js",
    "jsx",
    "mjs",
    "cjs",
    "ts",
    "tsx",
    "mts",
    "cts",
    "rs",
    "py",
    "toml",
    "yaml",
    "yml",
    "sh",
    "bash",
    "zsh",
    "sql",
    "c",
    "h",
    "cpp",
    "hpp",
    "cs",
    "go",
    "java",
    "ps1",
    "bat",
    "cmd",
    "gitignore",
    "editorconfig",
    "lock",
];

pub fn is_lightframe_image_ext(ext: &str) -> bool {
    let clean = ext.trim_start_matches('.');
    LIGHTFRAME_IMAGE_EXTS
        .iter()
        .any(|e| clean.eq_ignore_ascii_case(e))
}

pub fn is_lightpad_text_ext(ext: &str) -> bool {
    let clean = ext.trim_start_matches('.');
    LIGHTPAD_TEXT_EXTS
        .iter()
        .any(|e| clean.eq_ignore_ascii_case(e))
}

/// Companion that opens a file with extension `ext` on `Enter`/double-click, if any.
/// `.bat` and `.cmd` scripts are runnable, so they go to the shell; LightPad stays available for
/// them through the explicit "Open in LightPad" command. Scripts extracted from an archive
/// (`from_archive`) still go to LightPad, so browsing a download does not run them.
pub fn default_open_companion(ext: &str, from_archive: bool) -> Option<CompanionApp> {
    let clean = ext.trim_start_matches('.');
    let is_script = clean.eq_ignore_ascii_case("bat") || clean.eq_ignore_ascii_case("cmd");
    if is_lightframe_image_ext(clean) {
        Some(CompanionApp::LightFrame)
    } else if is_lightpad_text_ext(clean) && (from_archive || !is_script) {
        Some(CompanionApp::LightPad)
    } else {
        None
    }
}

pub fn file_ext_lower(path: &WidePath) -> String {
    let name = path.display_name();
    match name.rfind('.') {
        Some(idx) if idx + 1 < name.len() => name[idx + 1..].to_ascii_lowercase(),
        _ => String::new(),
    }
}

/// Returns true when `path` refers to a Windows drive root such as `C:\`, `C:`, or `\\?\C:\`.
pub fn is_drive_root(path: &WidePath) -> bool {
    let s = path.as_slice();
    let body = if s.len() >= 4
        && s[0] == b'\\' as u16
        && s[1] == b'\\' as u16
        && s[2] == b'?' as u16
        && s[3] == b'\\' as u16
    {
        &s[4..]
    } else {
        s
    };
    if body.len() < 2 || body.len() > 3 {
        return false;
    }
    let first_ascii = u8::try_from(body[0]).is_ok_and(|b| b.is_ascii_alphabetic());
    if !first_ascii || body[1] != b':' as u16 {
        return false;
    }
    body.len() == 2 || body[2] == b'\\' as u16 || body[2] == b'/' as u16
}

/// LightFrame folder browsing makes sense for real folders, not entire drive roots like `C:\`.
pub fn is_lightframe_folder_allowed(path: &WidePath) -> bool {
    !path.as_slice().is_empty() && !is_drive_root(path)
}

/// Returns true for known text/source files and extensionless files (e.g. `README`, `Makefile`),
/// while excluding binaries, images, media, archives, PDFs, etc.
pub fn is_lightpad_candidate_file(name_or_path: &str) -> bool {
    let trimmed = name_or_path.trim();
    if trimmed.is_empty() || trimmed.ends_with(['\\', '/']) {
        return false;
    }
    let file_name = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed);
    if file_name.is_empty() || (file_name.len() == 2 && file_name.as_bytes()[1] == b':') {
        return false;
    }
    match file_name.rfind('.') {
        None => true,
        Some(0) => {
            // Dotfiles like `.gitignore`, `.env`, `.bashrc`
            let ext = &file_name[1..];
            !ext.is_empty()
                && (is_lightpad_text_ext(ext)
                    || (!is_lightframe_image_ext(ext) && !is_known_binary_ext(ext)))
        }
        Some(idx) if idx + 1 < file_name.len() => is_lightpad_text_ext(&file_name[idx + 1..]),
        Some(_) => false,
    }
}

pub fn is_lightpad_candidate_path(path: &WidePath) -> bool {
    if is_drive_root(path) {
        return false;
    }
    let name = path.display_name();
    is_lightpad_candidate_file(&name)
}

fn is_known_binary_ext(ext: &str) -> bool {
    const BINARY_EXTS: &[&str] = &[
        "exe", "dll", "sys", "msi", "cab", "zip", "7z", "rar", "tar", "gz", "xz", "iso", "img",
        "vhd", "vhdx", "mp3", "mp4", "mkv", "avi", "mov", "wav", "flac", "pdf", "doc", "docx",
        "xls", "xlsx", "ppt", "pptx", "bin", "dat", "lnk", "ico", "cur",
    ];
    BINARY_EXTS.iter().any(|e| ext.eq_ignore_ascii_case(e))
}

pub fn resolve_companion_exe(
    app: CompanionApp,
    mode: EverythingMode,
    custom_path: &str,
) -> Option<PathBuf> {
    match mode {
        EverythingMode::Disabled => None,
        EverythingMode::Custom => {
            let trimmed = custom_path.trim();
            if trimmed.is_empty() {
                return None;
            }
            let p = PathBuf::from(trimmed);
            if p.is_absolute() && p.is_file() {
                Some(p)
            } else {
                None
            }
        }
        EverythingMode::Auto => match app {
            CompanionApp::LightPad => detect_lightpad_exe(),
            CompanionApp::LightFrame => detect_lightframe_exe(),
        },
    }
}

fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    unsafe {
        let Ok(pwstr) = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) else {
            return None;
        };
        let wp = WidePath::from_slice(pwstr.as_wide());
        CoTaskMemFree(Some(pwstr.0 as *const _));
        Some(PathBuf::from(wp.to_os_string()))
    }
}

fn sibling_apps_root() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    exe.parent()?.parent().map(Path::to_path_buf)
}

fn detect_lightpad_exe() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(root) = sibling_apps_root() {
        candidates.push(root.join("Lightpad").join("Lightpad.exe"));
        candidates.push(root.join("Lightpad").join("lightpad.exe"));
    }
    candidates.push(PathBuf::from(r"C:\apps\Lightpad\Lightpad.exe"));
    candidates.push(PathBuf::from(r"C:\apps\Lightpad\lightpad.exe"));
    if let Some(local) = known_folder(&FOLDERID_LocalAppData) {
        candidates.push(local.join("Lightpad").join("Lightpad.exe"));
        candidates.push(local.join("Programs").join("Lightpad").join("Lightpad.exe"));
    }
    if let Some(hit) = candidates.into_iter().find(|p| p.is_file()) {
        return Some(hit);
    }

    if let Some(cmd) = read_reg_sz(
        HKEY_CURRENT_USER,
        r"Software\Classes\Applications\lightpad.exe\shell\open\command",
        "",
    ) && let Some(exe) = extract_exe_from_command(&cmd)
        && exe.is_file()
    {
        return Some(exe);
    }
    None
}

fn detect_lightframe_exe() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(root) = sibling_apps_root() {
        candidates.push(root.join("LightFrame").join("lightframe.exe"));
        candidates.push(root.join("LightFrame").join("LightFrame.exe"));
    }
    candidates.push(PathBuf::from(r"C:\apps\LightFrame\lightframe.exe"));
    candidates.push(PathBuf::from(r"C:\apps\LightFrame\LightFrame.exe"));
    if let Some(local) = known_folder(&FOLDERID_LocalAppData) {
        candidates.push(local.join("LightFrame").join("lightframe.exe"));
        candidates.push(
            local
                .join("Programs")
                .join("LightFrame")
                .join("lightframe.exe"),
        );
    }
    if let Some(pf) = known_folder(&FOLDERID_ProgramFiles) {
        candidates.push(pf.join("LightFrame").join("lightframe.exe"));
    }
    if let Some(hit) = candidates.into_iter().find(|p| p.is_file()) {
        return Some(hit);
    }

    find_uninstall_exe("LightFrame", "lightframe.exe")
}

fn extract_exe_from_command(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        return Some(PathBuf::from(&rest[..end]));
    }
    let exe_part = trimmed.split_whitespace().next()?;
    Some(PathBuf::from(exe_part))
}

fn find_uninstall_exe(display_name: &str, exe_name: &str) -> Option<PathBuf> {
    let base_key = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
    let base_w: Vec<u16> = base_key.encode_utf16().chain(Some(0)).collect();

    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        unsafe {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(root, PCWSTR(base_w.as_ptr()), Some(0), KEY_READ, &mut hkey).is_err() {
                continue;
            }
            let mut idx = 0u32;
            let mut name_buf = [0u16; 256];
            loop {
                let mut len = name_buf.len() as u32;
                if RegEnumKeyExW(
                    hkey,
                    idx,
                    Some(PWSTR(name_buf.as_mut_ptr())),
                    &mut len,
                    None,
                    None,
                    None,
                    None,
                )
                .is_err()
                {
                    break;
                }
                let sub = String::from_utf16_lossy(&name_buf[..len as usize]);
                let full_sub = format!(r"{base_key}\{sub}");
                if let Some(name) = read_reg_sz(root, &full_sub, "DisplayName")
                    && name.eq_ignore_ascii_case(display_name)
                {
                    if let Some(icon) = read_reg_sz(root, &full_sub, "DisplayIcon") {
                        let cleaned = icon.trim().trim_matches('"');
                        let p = PathBuf::from(cleaned.split(',').next().unwrap_or(cleaned));
                        if p.is_file() {
                            let _ = RegCloseKey(hkey);
                            return Some(p);
                        }
                    }
                    if let Some(loc) = read_reg_sz(root, &full_sub, "InstallLocation") {
                        let cleaned = loc.trim().trim_matches('"');
                        let p = PathBuf::from(cleaned).join(exe_name);
                        if p.is_file() {
                            let _ = RegCloseKey(hkey);
                            return Some(p);
                        }
                    }
                }
                idx += 1;
            }
            let _ = RegCloseKey(hkey);
        }
    }
    None
}

fn read_reg_sz(root: HKEY, subkey: &str, value_name: &str) -> Option<String> {
    let sub_w: Vec<u16> = subkey.encode_utf16().chain(Some(0)).collect();
    let val_w: Vec<u16> = value_name.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(root, PCWSTR(sub_w.as_ptr()), Some(0), KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut bytes: u32 = 0;
        let res = RegGetValueW(
            hkey,
            None,
            PCWSTR(val_w.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut bytes),
        );
        if res.is_err() || !(2..=32 * 1024).contains(&bytes) {
            let _ = RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
        let mut kind = REG_VALUE_TYPE(REG_SZ.0);
        let res = RegGetValueW(
            hkey,
            None,
            PCWSTR(val_w.as_ptr()),
            RRF_RT_REG_SZ,
            Some(&mut kind),
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut bytes),
        );
        let _ = RegCloseKey(hkey);
        if res.is_err() {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }
}

pub fn build_companion_cmdline(exe: &Path, targets: &[WidePath]) -> Vec<u16> {
    let exe_str = exe.to_string_lossy();
    let mut cmd = quote_win32_arg(&exe_str);
    for t in targets {
        cmd.push(' ');
        cmd.push_str(&quote_win32_arg(&t.to_string_lossy()));
    }
    cmd.encode_utf16().chain(Some(0)).collect()
}

pub fn launch_companion(
    app: CompanionApp,
    mode: EverythingMode,
    custom_path: &str,
    targets: &[WidePath],
) -> Result<(), String> {
    if targets.is_empty() {
        return Err("No target items selected.".to_string());
    }
    let exe = resolve_companion_exe(app, mode, custom_path)
        .ok_or_else(|| format!("{} is not installed or configured.", app.display_name()))?;
    launch_companion_exe(&exe, targets, app.display_name())
}

pub fn launch_companion_exe(exe: &Path, targets: &[WidePath], label: &str) -> Result<(), String> {
    let exe_z = WidePath::from_os_str(exe.as_os_str()).to_wide_z();
    let mut cmdline_z = build_companion_cmdline(exe, targets);

    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();

    let res = unsafe {
        CreateProcessW(
            PCWSTR(exe_z.as_ptr()),
            Some(PWSTR(cmdline_z.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_UNICODE_ENVIRONMENT,
            None,
            None,
            &si,
            &mut pi,
        )
    };
    if let Err(e) = res {
        return Err(format!("Could not launch {label}: {}", e.message()));
    }
    unsafe {
        if !pi.hThread.is_invalid() {
            let _ = CloseHandle(pi.hThread);
        }
        if !pi.hProcess.is_invalid() {
            let _ = CloseHandle(pi.hProcess);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_lightframe_and_lightpad_extensions() {
        assert!(is_lightframe_image_ext("png"));
        assert!(is_lightframe_image_ext(".HEIC"));
        assert!(is_lightframe_image_ext("raf"));
        assert!(!is_lightframe_image_ext("txt"));

        assert!(is_lightpad_text_ext("rs"));
        assert!(is_lightpad_text_ext(".Markdown"));
        assert!(is_lightpad_text_ext("jsonc"));
        assert!(!is_lightpad_text_ext("png"));
    }

    #[test]
    fn scripts_open_via_shell_but_stay_lightpad_candidates() {
        for ext in ["bat", "cmd", "CMD", ".bat"] {
            assert_eq!(default_open_companion(ext, false), None, "{ext}");
            assert_eq!(
                default_open_companion(ext, true),
                Some(CompanionApp::LightPad),
                "{ext} from an archive"
            );
        }
        for name in ["build.bat", "run.CMD"] {
            assert!(is_lightpad_candidate_file(name), "{name}");
        }
        assert_eq!(
            default_open_companion("txt", false),
            Some(CompanionApp::LightPad)
        );
        assert_eq!(
            default_open_companion("ps1", false),
            Some(CompanionApp::LightPad)
        );
        assert_eq!(
            default_open_companion("png", false),
            Some(CompanionApp::LightFrame)
        );
        for ext in ["iso", "vhd", "cpl", "ttf", "exe", ""] {
            assert_eq!(default_open_companion(ext, false), None, "{ext}");
            assert_eq!(default_open_companion(ext, true), None, "{ext}");
        }
    }

    #[test]
    fn disabled_and_custom_modes_respect_configuration() {
        assert!(
            resolve_companion_exe(CompanionApp::LightPad, EverythingMode::Disabled, "").is_none()
        );
        assert!(
            resolve_companion_exe(
                CompanionApp::LightFrame,
                EverythingMode::Custom,
                "relative/path.exe"
            )
            .is_none()
        );
        let cur = std::env::current_exe().unwrap();
        assert_eq!(
            resolve_companion_exe(
                CompanionApp::LightPad,
                EverythingMode::Custom,
                &cur.to_string_lossy()
            )
            .as_deref(),
            Some(cur.as_path())
        );
    }

    #[test]
    fn builds_quoted_companion_cmdline_with_special_chars() {
        let exe = Path::new(r"C:\apps\Lightpad\Lightpad.exe");
        let p1 = WidePath::from_str_lossless(r"C:\Docs\A & B\notes.md");
        let p2 = WidePath::from_str_lossless(r"C:\Temp\café");
        let p3 = WidePath::from_str_lossless(r"C:\");
        let wide = build_companion_cmdline(exe, &[p1, p2, p3]);
        let s = String::from_utf16_lossy(&wide[..wide.len() - 1]);
        assert_eq!(
            s,
            r#""C:\apps\Lightpad\Lightpad.exe" "C:\Docs\A & B\notes.md" "C:\Temp\café" "C:\\""#
        );
    }

    #[test]
    fn filters_drive_roots_and_lightpad_candidates() {
        // Drive roots vs normal folders
        let c_root = WidePath::from_str_lossless(r"C:\");
        let c_bare = WidePath::from_str_lossless("c:");
        let c_ext = WidePath::from_str_lossless(r"\\?\D:\");
        let photos = WidePath::from_str_lossless(r"C:\Users\Alex\Pictures");
        let unc = WidePath::from_str_lossless(r"\\server\share");

        assert!(is_drive_root(&c_root));
        assert!(is_drive_root(&c_bare));
        assert!(is_drive_root(&c_ext));
        assert!(!is_drive_root(&photos));
        assert!(!is_drive_root(&unc));

        assert!(!is_lightframe_folder_allowed(&c_root));
        assert!(!is_lightframe_folder_allowed(&c_bare));
        assert!(is_lightframe_folder_allowed(&photos));
        assert!(is_lightframe_folder_allowed(&unc));

        // LightPad candidate files: text + extensionless allowed, binaries/media/archives/images rejected
        assert!(is_lightpad_candidate_file("notes.txt"));
        assert!(is_lightpad_candidate_file(r"C:\src\main.rs"));
        assert!(is_lightpad_candidate_file("README"));
        assert!(is_lightpad_candidate_file(r"C:\proj\Makefile"));
        assert!(is_lightpad_candidate_file(".gitignore"));
        assert!(is_lightpad_candidate_file(".bashrc"));
        assert!(!is_lightpad_candidate_file("app.exe"));
        assert!(!is_lightpad_candidate_file("module.dll"));
        assert!(!is_lightpad_candidate_file("archive.zip"));
        assert!(!is_lightpad_candidate_file("archive.7z"));
        assert!(!is_lightpad_candidate_file("clip.mp4"));
        assert!(!is_lightpad_candidate_file("manual.pdf"));
        assert!(!is_lightpad_candidate_file("disk.iso"));
        assert!(!is_lightpad_candidate_file("photo.png"));
        assert!(!is_lightpad_candidate_file(r"C:\"));
        assert!(!is_lightpad_candidate_file(""));

        assert!(is_lightpad_candidate_path(&WidePath::from_str_lossless(
            r"C:\proj\Cargo.toml"
        )));
        assert!(is_lightpad_candidate_path(&WidePath::from_str_lossless(
            r"C:\proj\Dockerfile"
        )));
        assert!(!is_lightpad_candidate_path(&c_root));
        assert!(!is_lightpad_candidate_path(&WidePath::from_str_lossless(
            r"C:\setup.exe"
        )));
    }
}
