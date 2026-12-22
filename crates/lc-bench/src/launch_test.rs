//! Checks that a built exe really starts: its window appears and answers, it shows a folder, and
//! it closes normally with exit code 0. CI runs this before a release is published.

use crate::{TestSettings, has_final_sorted_paint, lc_command};
use std::fs;
use std::path::Path;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW,
    SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_CLOSE, WM_NULL,
};
use windows::core::BOOL;

/// `MAIN_WND_CLASS_NAME` of the application. An error message box has another class.
const MAIN_WINDOW_CLASS: &str = "LightCommanderMainWnd";
/// Generous for each step: a CI machine may scan the new exe before it starts.
const STEP_TIMEOUT: Duration = Duration::from_secs(60);

/// Stops the launched process if the test ends before it has exited.
struct Launched(Child);

impl Drop for Launched {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Never touches the user's settings: `lc_command` always passes a temporary settings file, and
/// with one the application also leaves the jump list, other windows and the updater alone.
pub fn run(exe: &Path) -> Result<(), String> {
    if !exe.is_file() {
        return Err(format!("Executable not found: {}", exe.display()));
    }
    let settings = TestSettings::new()?;
    let folder = settings.dir.join("folder");
    fs::create_dir(&folder).map_err(|e| e.to_string())?;
    fs::write(folder.join("file.txt"), "test").map_err(|e| e.to_string())?;
    let metrics = settings.dir.join("metrics.jsonl");

    let start = Instant::now();
    let mut app = Launched(
        lc_command(exe, &folder, &metrics, &settings)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Could not start {}: {e}", exe.display()))?,
    );
    let pid = app.0.id();
    let hwnd = wait_for(&mut app, "its window to appear", || main_window_of(pid))?;
    println!("Window appeared after {} ms", start.elapsed().as_millis());
    wait_for(&mut app, "the folder to be shown", || {
        has_final_sorted_paint(&metrics).then_some(())
    })?;
    println!("Folder shown after {} ms", start.elapsed().as_millis());
    if !answers(hwnd) {
        return Err("The window does not answer messages".into());
    }

    unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }
        .map_err(|e| format!("Could not close the window: {e}"))?;
    let closed = Instant::now();
    loop {
        if let Some(status) = app.0.try_wait().map_err(|e| e.to_string())? {
            println!(
                "Exited {} ms after closing: {status}",
                closed.elapsed().as_millis()
            );
            return if status.success() {
                Ok(())
            } else {
                Err(format!("Closing the window ended with {status}"))
            };
        }
        if closed.elapsed() > STEP_TIMEOUT {
            return Err("The process still runs after its window was closed".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Polls `check` until it returns a value, the process exits or the time limit is reached.
fn wait_for<T>(
    app: &mut Launched,
    what: &str,
    mut check: impl FnMut() -> Option<T>,
) -> Result<T, String> {
    let start = Instant::now();
    loop {
        if let Some(status) = app.0.try_wait().map_err(|e| e.to_string())? {
            return Err(format!(
                "The process exited early ({status}) while waiting for {what}"
            ));
        }
        if let Some(value) = check() {
            return Ok(value);
        }
        if start.elapsed() > STEP_TIMEOUT {
            return Err(format!("Waited {} s for {what}", STEP_TIMEOUT.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn answers(hwnd: HWND) -> bool {
    let timeout_ms = STEP_TIMEOUT.as_millis() as u32;
    let flags = SMTO_ABORTIFHUNG;
    unsafe { SendMessageTimeoutW(hwnd, WM_NULL, WPARAM(0), LPARAM(0), flags, timeout_ms, None) }.0
        != 0
}

fn main_window_of(pid: u32) -> Option<HWND> {
    unsafe extern "system" fn visit(hwnd: HWND, found: LPARAM) -> BOOL {
        let found = unsafe { &mut *(found.0 as *mut (u32, Option<HWND>)) };
        let mut pid = 0;
        let mut class = [0u16; 64];
        let len = unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            GetClassNameW(hwnd, &mut class)
        };
        let is_main = pid == found.0
            && String::from_utf16_lossy(&class[..len.max(0) as usize]) == MAIN_WINDOW_CLASS
            && unsafe { IsWindowVisible(hwnd) }.as_bool();
        if is_main {
            found.1 = Some(hwnd);
        }
        BOOL::from(!is_main)
    }
    let mut found = (pid, None);
    unsafe {
        // Reports an error when the callback stops early, which here means success.
        let _ = EnumWindows(Some(visit), LPARAM(&mut found as *mut _ as isize));
    }
    found.1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exe_that_exits_early_fails() {
        let exe = Path::new(r"C:\Windows\System32\hostname.exe");
        let err = run(exe).unwrap_err();
        assert!(err.contains("exited early"), "{err}");
    }

    #[test]
    fn the_window_class_is_the_one_the_application_registers() {
        let src = include_str!("../../../src/shell/default_explorer.rs");
        assert!(src.contains(&format!(
            "MAIN_WND_CLASS_NAME: &str = \"{MAIN_WINDOW_CLASS}\""
        )));
    }
}
