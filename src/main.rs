#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod crash;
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
use crate::model::location::{Location, parse_address_input, resolve_cli_path};
use crate::settings::load_settings;
use crate::shell::default_explorer::{
    DefaultExplorerOptions, ShellOpenDecision, classify_shell_open_target,
    register_default_explorer, restore_default_explorer, spawn_windows_explorer_raw,
    try_handoff_to_existing_window, try_handoff_unpin,
};
use crate::ui::theme::ThemeKind;
use crate::ui::window::{
    AppWindow, LaunchOptions, RelaunchTabs, try_handle_ctrl_mousewheel,
    try_handle_listview_middle_click, try_handle_treeview_middle_click,
};
use std::path::PathBuf;
use std::sync::Arc;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::UI::Controls::{
    ICC_BAR_CLASSES, ICC_LISTVIEW_CLASSES, ICC_TREEVIEW_CLASSES, INITCOMMONCONTROLSEX,
    InitCommonControlsEx,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GA_ROOT, GetAncestor, GetMessageW, IsDialogMessageW, MSG, TranslateMessage,
    WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEWHEEL, WM_SYSKEYDOWN,
    WM_XBUTTONUP,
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
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    crash::install(crash::log_path(&args));
    update::cleanup_old_binary();
    let opts = match parse_args(&args, start_qpc) {
        Ok(CliAction::Launch(o)) => *o,
        Ok(CliAction::ExitOk) => std::process::exit(0),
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
        dwICC: ICC_LISTVIEW_CLASSES | ICC_TREEVIEW_CLASSES | ICC_BAR_CLASSES,
    };
    unsafe {
        let _ = InitCommonControlsEx(&icc);
    }

    if opts.shell_integrations {
        let wide: Vec<u16> = format!("{}\0", crate::shell::jumplist::APP_USER_MODEL_ID)
            .encode_utf16()
            .collect();
        unsafe {
            let _ = windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(
                windows::core::PCWSTR(wide.as_ptr()),
            );
        }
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
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if msg.message == WM_LBUTTONDOWN {
                window.note_listview_lbutton_down(msg.hwnd, msg.lParam);
            }
            if msg.message == WM_LBUTTONDBLCLK {
                window.note_listview_lbutton_dblclk(msg.hwnd);
            }
            if msg.message == WM_MBUTTONUP
                && (try_handle_listview_middle_click(&window, msg.hwnd, msg.lParam)
                    || try_handle_treeview_middle_click(&window, msg.hwnd, msg.lParam))
            {
                continue;
            }
            if msg.message == WM_MOUSEWHEEL
                && try_handle_ctrl_mousewheel(&window, msg.hwnd, msg.wParam)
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
                let vk = (msg.wParam.0 & 0xFFFF) as u16;
                if root == window.hwnd() && window.handle_global_keydown(vk, msg.lParam, focus) {
                    continue;
                }
                if window.handle_side_window_keydown(root, msg.hwnd, vk) {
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

enum CliAction {
    Launch(Box<LaunchOptions>),
    ExitOk,
}

fn parse_args(args: &[String], start_qpc: u64) -> Result<CliAction, String> {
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
    let mut relaunch_tabs = RelaunchTabs::default();
    let mut positional: Option<String> = None;
    let mut register_default = false;
    let mut restore_default = false;
    let mut no_win_e = false;
    let mut force_restore = false;
    let mut force_new_window = false;
    let mut shell_open_arg: Option<Option<String>> = None;
    let mut unpin_folder: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            // Only says why the app starts. Older versions pass nothing else.
            "--relaunch" => {}
            "--relaunch-tab" | "--relaunch-active-tab" => {
                i += 1;
                let tab = args.get(i).ok_or("A relaunch tab requires a path")?;
                // Reads no disk, and a tab that makes no sense must not stop the start.
                if let Ok(location) = parse_address_input(tab, None) {
                    if a == "--relaunch-active-tab" {
                        relaunch_tabs.active = relaunch_tabs.tabs.len();
                    }
                    relaunch_tabs.tabs.push(location);
                }
            }
            "--register-default-explorer" => {
                register_default = true;
            }
            "--restore-default-explorer" => {
                restore_default = true;
            }
            "--no-win-e" => {
                no_win_e = true;
            }
            "--force" => {
                force_restore = true;
            }
            "--new-window" => {
                force_new_window = true;
            }
            "--jump" | "--jump-pin" => {
                i += 1;
                let target = args.get(i).ok_or("A jump list target requires a path")?;
                if shell_open_arg.is_some() {
                    return Err("Only one folder can be opened from the command line.".to_string());
                }
                shell_open_arg = Some(Some(target.clone()));
            }
            "--unpin-folder" => {
                i += 1;
                let target = args.get(i).ok_or("--unpin-folder requires a path")?;
                unpin_folder = Some(target.clone());
            }
            "--shell-open" => {
                if let Some(next) = args.get(i + 1)
                    && !next.starts_with("--")
                {
                    i += 1;
                    shell_open_arg = Some(Some(next.clone()));
                } else {
                    shell_open_arg = Some(None);
                }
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

    if register_default && restore_default {
        return Err(
            "Cannot combine --register-default-explorer and --restore-default-explorer."
                .to_string(),
        );
    }
    if register_default {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        register_default_explorer(
            &exe,
            DefaultExplorerOptions {
                include_win_e: !no_win_e,
            },
        )?;
        return Ok(CliAction::ExitOk);
    }
    if restore_default {
        restore_default_explorer(force_restore)?;
        return Ok(CliAction::ExitOk);
    }

    if let Some(raw) = unpin_folder {
        let is_bench_or_test = !bench_actions.is_empty()
            || bench_exit_after_settled_ms.is_some()
            || metrics_path.is_some()
            || settings_override.is_some()
            || fake_mode.is_some();
        if !is_bench_or_test {
            let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
            let wp = resolve_cli_path(&raw, &cwd).map_err(|e| e.user_message().to_string())?;
            if !try_handoff_unpin(&wp) {
                unpin_saved_folder(&wp)?;
            }
        }
        return Ok(CliAction::ExitOk);
    }

    if let Some(opt_raw) = shell_open_arg {
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        match classify_shell_open_target(opt_raw.as_deref(), &cwd) {
            ShellOpenDecision::FallbackToExplorer { raw_arg } => {
                spawn_windows_explorer_raw(&raw_arg)?;
                return Ok(CliAction::ExitOk);
            }
            ShellOpenDecision::OpenInLightCommander {
                location,
                select_entry: sel,
            } => {
                let is_bench_or_test = !bench_actions.is_empty()
                    || bench_exit_after_settled_ms.is_some()
                    || metrics_path.is_some()
                    || settings_override.is_some()
                    || fake_mode.is_some();
                if !force_new_window && !is_bench_or_test {
                    let loaded = load_settings(None);
                    if loaded.settings.open_external_in_existing_window
                        && try_handoff_to_existing_window(location.as_ref(), sel.as_ref())
                    {
                        return Ok(CliAction::ExitOk);
                    }
                }
                initial_location = location;
                select_entry = sel;
            }
        }
    } else if let Some(pos) = positional {
        if pos.eq_ignore_ascii_case("Recycle Bin") {
            initial_location = Some(Location::RecycleBin);
        } else if pos.eq_ignore_ascii_case("This PC") {
            initial_location = Some(Location::ThisPc);
        } else {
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
    }

    let metrics = match metrics_path {
        Some(p) => Some(Arc::new(MetricsSink::open(p, start_qpc)?)),
        None => None,
    };
    let shell_integrations = bench_actions.is_empty()
        && bench_exit_after_settled_ms.is_none()
        && metrics.is_none()
        && settings_override.is_none()
        && fake_mode.is_none();

    Ok(CliAction::Launch(Box::new(LaunchOptions {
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
        relaunch_tabs,
        shell_integrations,
    })))
}

struct HeadlessComGuard(bool);
impl Drop for HeadlessComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                windows::Win32::System::Com::CoUninitialize();
            }
        }
    }
}

fn unpin_saved_folder(path: &crate::model::location::WidePath) -> Result<(), String> {
    let loaded = load_settings(None);
    let mut settings = loaded.settings.clone();
    let target = path.to_string_lossy();
    let before = settings.pins.len();
    settings
        .pins
        .retain(|pin| !crate::shell::jumplist::paths_equal_jump(&pin.path, &target));
    if settings.pins.len() == before {
        return Ok(());
    }
    settings.pins_seeded = true;
    let dirty = crate::settings::DirtyFields {
        pins: true,
        ..Default::default()
    };
    crate::settings::save_settings_merged(&loaded.path, &loaded.settings, &settings, dirty)?;

    let _com = HeadlessComGuard(
        unsafe {
            windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
            )
        }
        .is_ok(),
    );
    let app_z: Vec<u16> = format!("{}\0", crate::shell::jumplist::APP_USER_MODEL_ID)
        .encode_utf16()
        .collect();
    unsafe {
        let _ = windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(
            windows::core::PCWSTR(app_z.as_ptr()),
        );
    }
    if let Ok(exe) = std::env::current_exe() {
        let exe_z = crate::model::location::WidePath::from_os_str(exe.as_os_str()).to_wide_z();
        let drives = crate::fs::drives::enumerate_drives();
        let folders = crate::fs::drives::query_default_pinned_folders();
        let _ = crate::shell::jumplist::commit_jump_list(&exe_z, &settings.pins, &drives, &folders);
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    fn relaunched(tabs: &[&str], active: usize) -> Box<LaunchOptions> {
        let tabs: Vec<String> = tabs.iter().map(|t| t.to_string()).collect();
        let settings = PathBuf::from(r"C:\t t\s.json");
        let args: Vec<String> = update::relaunch_args(&tabs, active, Some(&settings))
            .into_iter()
            .map(|a| a.into_string().unwrap())
            .collect();
        match parse_args(&args, 0) {
            Ok(CliAction::Launch(opts)) => {
                assert_eq!(opts.settings_override, Some(settings));
                opts
            }
            _ => panic!("{args:?} did not start the app"),
        }
    }

    fn opened(opts: &LaunchOptions) -> Vec<String> {
        let tabs = &opts.relaunch_tabs.tabs;
        tabs.iter().map(|t| t.edit_string()).collect()
    }

    #[test]
    fn relaunch_arguments_open_the_same_tabs() {
        let tabs = [
            r"C:\",
            "This PC",
            r"\\server\share\a b",
            "Recycle Bin",
            r"C:\x\b.zip\in",
        ];
        let opts = relaunched(&tabs, 2);
        assert_eq!(opened(&opts), tabs);
        assert_eq!(opts.relaunch_tabs.active, 2);

        // A tab that cannot be read must not stop the start or shift the active one.
        let opts = relaunched(&["shell:x", r"C:\a", r"C:\b"], 1);
        assert_eq!(opened(&opts), [r"C:\a", r"C:\b"]);
        assert_eq!(opts.relaunch_tabs.active, 0);
    }

    #[test]
    fn relaunch_arguments_fit_a_command_line_and_keep_the_active_tab() {
        let long: Vec<String> = (0..300)
            .map(|i| format!(r"C:\{}{i:03}", "x".repeat(200)))
            .collect();
        let refs: Vec<&str> = long.iter().map(String::as_str).collect();
        let opts = relaunched(&refs, 299);
        let open = opened(&opts);
        assert!((100..300).contains(&open.len()));
        assert_eq!(open[opts.relaunch_tabs.active], long[299]);
        let chars: usize = open.iter().map(|t| t.len() + 25).sum();
        assert!(chars <= 30_000, "{chars}");
    }
}
