use crate::model::location::WidePath;
use crate::settings::EverythingMode;
use crate::shell::everything_ipc::find_everything_ipc_window;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, OpenProcess, PROCESS_INFORMATION,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    STARTUPINFOW,
};
use windows::Win32::UI::Shell::{
    FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
use windows::core::{PCWSTR, PWSTR};

/// Resolve the Everything executable lazily (never on startup path).
pub fn resolve_everything_exe(mode: EverythingMode, custom_path: &str) -> Option<PathBuf> {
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
        EverythingMode::Auto => default_installed_everything(),
    }
}

pub fn running_everything_exe() -> Option<PathBuf> {
    let hwnd = find_everything_ipc_window()?;
    let mut pid = 0u32;
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 {
        return None;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()? };
    struct ProcGuard(HANDLE);
    impl Drop for ProcGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    let _guard = ProcGuard(handle);
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .ok()?;
    }
    if len == 0 {
        return None;
    }
    let wp = WidePath::from_slice(&buf[..len as usize]);
    let p = PathBuf::from(wp.to_os_string());
    if p.is_file() { Some(p) } else { None }
}

pub fn default_installed_everything() -> Option<PathBuf> {
    if let Some(running) = running_everything_exe() {
        return Some(running);
    }
    let mut roots = Vec::new();
    for folder_id in [&FOLDERID_ProgramFiles, &FOLDERID_ProgramFilesX86] {
        unsafe {
            if let Ok(pwstr) = SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, None) {
                let wp = WidePath::from_slice(pwstr.as_wide());
                CoTaskMemFree(Some(pwstr.0 as *const _));
                roots.push(PathBuf::from(wp.to_os_string()));
            }
        }
    }
    for pf in roots {
        let candidates = [
            pf.join("Everything").join("Everything.exe"),
            pf.join("Everything 1.5a").join("Everything64.exe"),
            pf.join("Everything 1.5a").join("Everything.exe"),
        ];
        if let Some(found) = candidates.into_iter().find(|p| p.is_file()) {
            return Some(found);
        }
    }
    None
}

/// Quote a single Windows command-line argument according to MSVCRT / CommandLineToArgvW rules,
/// properly escaping backslashes before quotes and trailing backslashes before the closing quote.
pub fn quote_win32_arg(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 4);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            out.push(ch);
            backslashes = 0;
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

#[allow(dead_code)]
pub fn build_everything_cmdline(exe: &Path, dir: &WidePath) -> Vec<u16> {
    build_everything_cmdline_with_query(exe, dir, None)
}

pub fn build_everything_cmdline_with_query(
    exe: &Path,
    dir: &WidePath,
    initial_query: Option<&str>,
) -> Vec<u16> {
    let exe_str = exe.to_string_lossy();
    let dir_str = dir.to_string_lossy();
    let mut cmd = format!(
        "{} -new-window -path {}",
        quote_win32_arg(&exe_str),
        quote_win32_arg(&dir_str)
    );
    if let Some(q) = initial_query.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.push_str(" -s ");
        cmd.push_str(&quote_win32_arg(q));
    }
    cmd.encode_utf16().chain(Some(0)).collect()
}

#[allow(dead_code)]
pub fn launch_everything_for_dir(
    mode: EverythingMode,
    custom_path: &str,
    dir: &WidePath,
) -> Result<(), String> {
    launch_everything_for_dir_with_query(mode, custom_path, dir, None)
}

pub fn launch_everything_for_dir_with_query(
    mode: EverythingMode,
    custom_path: &str,
    dir: &WidePath,
    initial_query: Option<&str>,
) -> Result<(), String> {
    let exe = resolve_everything_exe(mode, custom_path)
        .ok_or_else(|| "Everything is not installed or configured.".to_string())?;
    let exe_z: Vec<u16> = WidePath::from_os_str(exe.as_os_str()).to_wide_z();
    let mut cmdline_z = build_everything_cmdline_with_query(&exe, dir, initial_query);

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
        return Err(format!("Could not launch Everything: {}", e.message()));
    }
    unsafe {
        if !pi.hThread.is_invalid() {
            let _ = CloseHandle(pi.hThread);
        }
        if !pi.hProcess.is_invalid() {
            let _ = CloseHandle(pi.hProcess);
        }
        let _ = HANDLE::default();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win32_arg_quoting_handles_trailing_backslashes_spaces_unicode_and_ampersand() {
        assert_eq!(quote_win32_arg(r"C:\"), r#""C:\\""#);
        assert_eq!(
            quote_win32_arg(r"C:\Users\Alex\Alpha & Beta café\"),
            r#""C:\Users\Alex\Alpha & Beta café\\""#
        );
        assert_eq!(
            quote_win32_arg(r"C:\Users\Alex\Projects"),
            r#""C:\Users\Alex\Projects""#
        );

        let exe = Path::new(r"C:\Tools\Everything.exe");
        let dir = WidePath::from_str_lossless(r"D:\Work");
        let with_q = build_everything_cmdline_with_query(exe, &dir, Some("*.rs"));
        let s = String::from_utf16_lossy(&with_q[..with_q.len() - 1]);
        assert!(s.contains(r#"-path "D:\Work""#));
        assert!(s.ends_with(r#"-s "*.rs""#));
    }
}
