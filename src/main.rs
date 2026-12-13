#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod fs;
mod jobs;
mod metrics;
mod model;
mod settings;
mod shell;
mod ui;
mod update;

use crate::fs::fake_provider::FakeMode;
use crate::metrics::{MetricsSink, qpc_now};
use crate::model::entry::{EntryKey, StorageLimits};
use crate::model::location::{Location, resolve_cli_path};
use crate::ui::theme::ThemeKind;
use crate::ui::window::{AppWindow, LaunchOptions, try_handle_listview_middle_click};
use std::path::PathBuf;
use std::sync::Arc;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, ICC_TREEVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GA_ROOT, GetAncestor, GetMessageW, IsDialogMessageW, MSG, TranslateMessage,
    WM_KEYDOWN, WM_MBUTTONUP, WM_SYSKEYDOWN, WM_XBUTTONUP,
};

struct OleGuard;
impl Drop for OleGuard {
    fn drop(&mut self) {
        unsafe {
            OleUninitialize();
        }
    }
}

fn main() {
    let start_qpc = qpc_now();
    update::cleanup_old_binary();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let opts = match parse_args(&args, start_qpc) {
        Ok(o) => o,
        Err(msg) => {
            show_cli_error(&msg);
            std::process::exit(2);
        }
    };

    unsafe {
        if OleInitialize(None).is_err() {
            std::process::exit(1);
        }
    }
    let _ole = OleGuard;

    let icc = INITCOMMONCONTROLSEX {
        dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_LISTVIEW_CLASSES | ICC_TREEVIEW_CLASSES,
    };
    unsafe {
        let _ = InitCommonControlsEx(&icc);
    }

    let window = match AppWindow::create_and_show(opts) {
        Ok(w) => w,
        Err(e) => {
            show_cli_error(&e);
            std::process::exit(1);
        }
    };

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).into() {
            if msg.message == WM_MBUTTONUP
                && try_handle_listview_middle_click(&window, msg.hwnd, msg.lParam)
            {
                continue;
            }
            if msg.message == WM_XBUTTONUP {
                let root = GetAncestor(msg.hwnd, GA_ROOT);
                let xb = ((msg.wParam.0 >> 16) & 0xFFFF) as u16;
                if root == window.hwnd() && window.handle_xbutton(xb) {
                    continue;
                }
            }
            if msg.message == WM_KEYDOWN || msg.message == WM_SYSKEYDOWN {
                let focus = GetFocus();
                let root = GetAncestor(msg.hwnd, GA_ROOT);
                if root == window.hwnd()
                    && window.handle_global_keydown((msg.wParam.0 & 0xFFFF) as u16, focus)
                {
                    continue;
                }
            }
            if IsDialogMessageW(window.hwnd(), &msg).as_bool() {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    window.shutdown();
}

fn parse_args(args: &[String], start_qpc: u64) -> Result<LaunchOptions, String> {
    let mut initial_location: Option<Location> = None;
    let mut select_entry: Option<EntryKey> = None;
    let mut limits = StorageLimits::default();
    let mut fake_mode: Option<FakeMode> = None;
    let mut metrics_path: Option<PathBuf> = None;
    let mut bench_actions: Vec<String> = Vec::new();
    let mut bench_exit_after_settled_ms: Option<u32> = None;
    let mut settings_override: Option<PathBuf> = None;
    let mut theme_override: Option<ThemeKind> = None;
    let mut size_override: Option<(i32, i32)> = None;
    let mut relaunch = false;
    let mut positional: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "--relaunch" => {
                relaunch = true;
            }
            "--select" => {
                i += 1;
                let target = args.get(i).ok_or("--select requires a file path")?;
                let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
                let wp =
                    resolve_cli_path(target, &cwd).map_err(|e| e.user_message().to_string())?;
                if let Some(parent) = wp.parent() {
                    select_entry = Some(EntryKey::from_slice(wp.file_name_u16()));
                    initial_location = Some(Location::FsPath(parent));
                } else {
                    initial_location = Some(Location::FsPath(wp));
                }
            }
            "--metrics-out" => {
                i += 1;
                let p = args.get(i).ok_or("--metrics-out requires a path")?;
                metrics_path = Some(PathBuf::from(p));
            }
            "--test-settings" => {
                i += 1;
                let p = args.get(i).ok_or("--test-settings requires a path")?;
                settings_override = Some(PathBuf::from(p));
            }
            "--test-theme" => {
                i += 1;
                let t = args.get(i).ok_or("--test-theme requires light|dark")?;
                theme_override = match t.as_str() {
                    "light" => Some(ThemeKind::Light),
                    "dark" => Some(ThemeKind::Dark),
                    "hc" => Some(ThemeKind::HighContrast),
                    _ => return Err(format!("Unknown --test-theme: {t}")),
                };
            }
            "--test-size" => {
                i += 1;
                let s = args.get(i).ok_or("--test-size requires WxH")?;
                let (w_s, h_s) = s.split_once('x').ok_or("Invalid --test-size WxH")?;
                let w = w_s.parse::<i32>().map_err(|_| "Invalid width")?;
                let h = h_s.parse::<i32>().map_err(|_| "Invalid height")?;
                size_override = Some((w, h));
            }
            "--test-entry-cap" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or("--test-entry-cap requires a number")?
                    .parse::<usize>()
                    .map_err(|_| "Invalid --test-entry-cap")?;
                limits.max_entries = v;
            }
            "--test-mem-cap" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or("--test-mem-cap requires bytes")?
                    .parse::<usize>()
                    .map_err(|_| "Invalid --test-mem-cap")?;
                limits.max_bytes = v;
            }
            "--test-fake-dir" => {
                i += 1;
                let mode_str = args.get(i).ok_or("--test-fake-dir requires a mode")?;
                fake_mode = FakeMode::parse(mode_str);
            }
            "--bench-action" => {
                i += 1;
                let act = args.get(i).ok_or("--bench-action requires an action")?;
                bench_actions.push(act.clone());
            }
            "--bench-actions-file" => {
                i += 1;
                let p = args.get(i).ok_or("--bench-actions-file requires a path")?;
                let txt = std::fs::read_to_string(p).map_err(|e| e.to_string())?;
                for line in txt.lines() {
                    let t = line.trim_end_matches('\r');
                    if !t.is_empty() {
                        bench_actions.push(t.to_string());
                    }
                }
            }
            "--bench-exit-after-settled-ms" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or("--bench-exit-after-settled-ms requires ms")?
                    .parse::<u32>()
                    .map_err(|_| "Invalid --bench-exit-after-settled-ms")?;
                bench_exit_after_settled_ms = Some(v);
            }
            s if s.starts_with('-') => {
                return Err(format!("Unknown switch: {s}"));
            }
            s => {
                if positional.is_some() || initial_location.is_some() {
                    return Err(format!("Unexpected extra argument: {s}"));
                }
                positional = Some(s.to_string());
            }
        }
        i += 1;
    }

    if let Some(pos) = positional {
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        let wp = resolve_cli_path(&pos, &cwd).map_err(|e| e.user_message().to_string())?;
        let ext = wp.to_extended_wide_z();
        let attrs = unsafe {
            windows::Win32::Storage::FileSystem::GetFileAttributesW(windows::core::PCWSTR(
                ext.as_ptr(),
            ))
        };
        if attrs != windows::Win32::Storage::FileSystem::INVALID_FILE_ATTRIBUTES
            && (attrs & 0x10) == 0
            && let Some(parent) = wp.parent()
        {
            select_entry = Some(EntryKey::from_slice(wp.file_name_u16()));
            initial_location = Some(Location::FsPath(parent));
        } else {
            initial_location = Some(Location::FsPath(wp));
        }
    }

    let metrics = match metrics_path {
        Some(p) => Some(Arc::new(MetricsSink::open(p, start_qpc)?)),
        None => None,
    };

    Ok(LaunchOptions {
        initial_location,
        select_entry,
        limits,
        fake_mode,
        bench_actions,
        bench_exit_after_settled_ms,
        metrics,
        settings_override,
        theme_override,
        size_override,
        relaunch,
    })
}

fn show_cli_error(msg: &str) {
    let text_w: Vec<u16> = msg.encode_utf16().chain(Some(0)).collect();
    let title_w: Vec<u16> = "LightCommander\0".encode_utf16().collect();
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::MessageBoxW(
            Some(HWND::default()),
            windows::core::PCWSTR(text_w.as_ptr()),
            windows::core::PCWSTR(title_w.as_ptr()),
            windows::Win32::UI::WindowsAndMessaging::MB_OK
                | windows::Win32::UI::WindowsAndMessaging::MB_ICONERROR,
        );
    }
}
