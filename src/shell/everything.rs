use crate::model::location::WidePath;
use crate::settings::EverythingMode;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::Win32::UI::Shell::{FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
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

pub fn default_installed_everything() -> Option<PathBuf> {
    let pf = unsafe {
        let Ok(pwstr) = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None) else {
            return None;
        };
        let wp = WidePath::from_slice(pwstr.as_wide());
        CoTaskMemFree(Some(pwstr.0 as *const _));
        PathBuf::from(wp.to_os_string())
    };
    let candidates = [
        pf.join("Everything").join("Everything.exe"),
        pf.join("Everything 1.5a").join("Everything64.exe"),
        pf.join("Everything 1.5a").join("Everything.exe"),
    ];
    candidates.into_iter().find(|p| p.is_file())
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

pub fn build_everything_cmdline(exe: &Path, dir: &WidePath) -> Vec<u16> {
    let exe_str = exe.to_string_lossy();
    let dir_str = dir.to_string_lossy();
    let cmd = format!(
        "{} -new-window -path {}",
        quote_win32_arg(&exe_str),
        quote_win32_arg(&dir_str)
    );
    cmd.encode_utf16().chain(Some(0)).collect()
}

pub fn launch_everything_for_dir(
    mode: EverythingMode,
    custom_path: &str,
    dir: &WidePath,
) -> Result<(), String> {
    let exe = resolve_everything_exe(mode, custom_path)
        .ok_or_else(|| "Everything is not installed or configured.".to_string())?;
    let exe_z: Vec<u16> = WidePath::from_os_str(exe.as_os_str()).to_wide_z();
    let mut cmdline_z = build_everything_cmdline(&exe, dir);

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
    }
}
