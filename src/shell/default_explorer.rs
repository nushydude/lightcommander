use crate::model::entry::EntryKey;
use crate::model::location::{Location, WidePath, resolve_cli_path};
use crate::shell::everything::quote_win32_arg;
use serde::{Deserialize, Serialize};
use std::ffi::c_void;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HWND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, GetFileAttributesW, INVALID_FILE_ATTRIBUTES,
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_READ, KEY_SET_VALUE, KEY_WRITE, REG_DWORD,
    REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE, RRF_NOEXPAND, RRF_RT_REG_DWORD,
    RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteKeyW,
    RegDeleteTreeW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegQueryInfoKeyW, RegSetValueExW,
};
use windows::Win32::UI::Shell::{
    FOLDERID_LocalAppData, KF_FLAG_DEFAULT, SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify,
    SHGetKnownFolderPath,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, EnumWindows, GetClassNameW, GetPropW, GetWindowThreadProcessId,
    IsWindowVisible, SMTO_ABORTIFHUNG, SMTO_NORMAL, SendMessageTimeoutW, WM_COPYDATA,
};
use windows::core::{BOOL, PCWSTR};

pub const MAIN_WND_CLASS_NAME: &str = "LightCommanderMainWnd";
pub const PROP_IS_BENCH_OR_TEST: &str = "LightCommander.BenchOrTest";
pub const LC_COPYDATA_OPEN_V1: usize = 0x4C43_4F50;
pub const LC_COPYDATA_UNPIN_V1: usize = 0x4C43_554E;
pub const WIN_E_CLSID: &str = "{52205fd8-5dfb-447d-801a-d0b52f2e83e1}";
const MANAGED_VALUE_NAME: &str = "LightCommanderManaged";
const MAX_BACKUP_BYTES: u64 = 256 * 1024;
const MAX_COPYDATA_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub struct RegistryScope {
    pub classes_root: String,
    pub notify_shell: bool,
}

impl RegistryScope {
    pub fn live() -> Self {
        Self {
            classes_root: r"Software\Classes".to_string(),
            notify_shell: true,
        }
    }

    #[cfg(test)]
    pub fn for_test(classes_root: String) -> Self {
        Self {
            classes_root,
            notify_shell: false,
        }
    }

    fn key(&self, rel: &str) -> String {
        if rel.is_empty() {
            self.classes_root.clone()
        } else {
            format!(r"{}\{rel}", self.classes_root)
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RegValueBackup {
    pub exists: bool,
    pub kind: Option<String>,
    pub value: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VerbGroupBackup {
    pub shell_key_existed: bool,
    pub shell_default: RegValueBackup,
    pub open_key_existed: bool,
    pub open_default: RegValueBackup,
    pub command_key_existed: bool,
    pub command_default: RegValueBackup,
    pub command_delegate_execute: RegValueBackup,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WinEBackup {
    pub clsid_key_existed: bool,
    pub shell_key_existed: bool,
    pub open_key_existed: bool,
    pub open_command_key_existed: bool,
    pub open_command_default: RegValueBackup,
    pub open_command_delegate_execute: RegValueBackup,
    pub opennewwindow_key_existed: bool,
    pub opennewwindow_command_key_existed: bool,
    pub opennewwindow_command_default: RegValueBackup,
    pub opennewwindow_command_delegate_execute: RegValueBackup,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DefaultExplorerBackup {
    pub version: u32,
    pub registered_exe: String,
    pub directory: VerbGroupBackup,
    pub drive: VerbGroupBackup,
    pub win_e: WinEBackup,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DefaultExplorerOptions {
    pub include_win_e: bool,
}

impl Default for DefaultExplorerOptions {
    fn default() -> Self {
        Self {
            include_win_e: true,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DefaultExplorerStatus {
    pub directory_registered: bool,
    pub drive_registered: bool,
    pub win_e_registered: bool,
    /// True when the `{52205fd8-...}` registry hook is present, because newer Windows 11
    /// builds (24H2/26H2) can bypass that CLSID on Win+E without any registry error.
    pub win_e_unverified: bool,
    pub registered_exe: Option<PathBuf>,
    pub registered_exe_matches_current: bool,
    pub registered_exe_exists: bool,
    pub backup_present: bool,
}

impl DefaultExplorerStatus {
    pub fn is_fully_registered(&self) -> bool {
        self.directory_registered && self.drive_registered
    }

    pub fn has_any_registration(&self) -> bool {
        self.directory_registered || self.drive_registered || self.win_e_registered
    }

    pub fn can_restore(&self) -> bool {
        self.has_any_registration() || self.backup_present
    }
}

pub fn default_backup_path() -> Option<PathBuf> {
    unsafe {
        let Ok(pwstr) = SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, None) else {
            return None;
        };
        let wp = WidePath::from_slice(pwstr.as_wide());
        CoTaskMemFree(Some(pwstr.0 as *const _));
        Some(
            PathBuf::from(wp.to_os_string())
                .join("LightCommander")
                .join("default-explorer-backup.json"),
        )
    }
}

pub fn inspect_default_explorer_status(current_exe: &Path) -> DefaultExplorerStatus {
    let scope = RegistryScope::live();
    let Some(backup_path) = default_backup_path() else {
        return DefaultExplorerStatus::default();
    };
    inspect_default_explorer_status_at(&scope, &backup_path, current_exe)
}

pub fn inspect_default_explorer_status_at(
    scope: &RegistryScope,
    backup_path: &Path,
    current_exe: &Path,
) -> DefaultExplorerStatus {
    let dir_cmd = read_verb_command(&scope.key(r"Directory\shell"), "open");
    let drive_cmd = read_verb_command(&scope.key(r"Drive\shell"), "open");
    let win_e_new_cmd = read_clsid_command(
        &scope.key(&format!(r"CLSID\{WIN_E_CLSID}\shell\opennewwindow\command")),
    );
    let win_e_open_cmd =
        read_clsid_command(&scope.key(&format!(r"CLSID\{WIN_E_CLSID}\shell\open\command")));

    let dir_reg = dir_cmd
        .as_ref()
        .is_some_and(|c| c.is_lightcommander && c.default_is_open);
    let drive_reg = drive_cmd
        .as_ref()
        .is_some_and(|c| c.is_lightcommander && c.default_is_open);
    let win_e_reg = win_e_new_cmd.as_ref().is_some_and(|c| c.is_lightcommander)
        && win_e_open_cmd.as_ref().is_some_and(|c| c.is_lightcommander);

    let registered_exe = dir_cmd
        .as_ref()
        .filter(|c| c.is_lightcommander)
        .and_then(|c| c.exe_path.clone())
        .or_else(|| {
            drive_cmd
                .as_ref()
                .filter(|c| c.is_lightcommander)
                .and_then(|c| c.exe_path.clone())
        })
        .or_else(|| {
            win_e_new_cmd
                .as_ref()
                .filter(|c| c.is_lightcommander)
                .and_then(|c| c.exe_path.clone())
        });

    let registered_exe_matches_current = registered_exe
        .as_ref()
        .is_some_and(|p| paths_equal_ci(p, current_exe));
    let registered_exe_exists = registered_exe.as_ref().is_some_and(|p| p.is_file());

    DefaultExplorerStatus {
        directory_registered: dir_reg,
        drive_registered: drive_reg,
        win_e_registered: win_e_reg,
        win_e_unverified: win_e_reg,
        registered_exe,
        registered_exe_matches_current,
        registered_exe_exists,
        backup_present: backup_path.is_file(),
    }
}

pub fn register_default_explorer(
    exe_path: &Path,
    opts: DefaultExplorerOptions,
) -> Result<DefaultExplorerStatus, String> {
    let scope = RegistryScope::live();
    let backup_path = default_backup_path()
        .ok_or_else(|| "Could not resolve %LocalAppData% for backup storage.".to_string())?;
    register_default_explorer_at(&scope, &backup_path, exe_path, opts)
}

pub fn register_default_explorer_at(
    scope: &RegistryScope,
    backup_path: &Path,
    exe_path: &Path,
    opts: DefaultExplorerOptions,
) -> Result<DefaultExplorerStatus, String> {
    if !exe_path.is_absolute() || !exe_path.is_file() {
        return Err(format!(
            "LightCommander executable not found at '{}'.",
            exe_path.to_string_lossy()
        ));
    }
    let normalized_exe = fs::canonicalize(exe_path).unwrap_or_else(|_| exe_path.to_path_buf());
    let clean_exe_str = strip_extended_prefix_path(&normalized_exe);

    let backup_exists = backup_path.exists();
    if !backup_exists {
        let snapshot = capture_backup_snapshot(scope, &clean_exe_str);
        write_backup_atomic(backup_path, &snapshot)?;
    }

    let folder_cmd = format!("{} --shell-open \"%1\"", quote_win32_arg(&clean_exe_str));
    let home_cmd = format!("{} --shell-open", quote_win32_arg(&clean_exe_str));

    write_verb_registration(scope, "Directory", &folder_cmd)?;
    write_verb_registration(scope, "Drive", &folder_cmd)?;

    if opts.include_win_e {
        write_win_e_registration(scope, &home_cmd)?;
    } else {
        let loaded_backup = read_backup_if_valid(backup_path).ok().flatten();
        if let Some(ref bk) = loaded_backup {
            restore_win_e(scope, &bk.win_e)?;
        } else {
            clean_win_e_unbacked(scope, false)?;
        }
    }

    if scope.notify_shell {
        unsafe {
            SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
        }
    }

    Ok(inspect_default_explorer_status_at(
        scope,
        backup_path,
        exe_path,
    ))
}

pub fn restore_default_explorer(force: bool) -> Result<DefaultExplorerStatus, String> {
    let scope = RegistryScope::live();
    let backup_path = default_backup_path()
        .ok_or_else(|| "Could not resolve %LocalAppData% for backup storage.".to_string())?;
    let current_exe = std::env::current_exe().unwrap_or_default();
    restore_default_explorer_at(&scope, &backup_path, &current_exe, force)
}

pub fn restore_default_explorer_at(
    scope: &RegistryScope,
    backup_path: &Path,
    current_exe: &Path,
    force: bool,
) -> Result<DefaultExplorerStatus, String> {
    let parsed_backup = if backup_path.exists() {
        match read_backup_if_valid(backup_path) {
            Ok(Some(bk)) => Some(bk),
            Ok(None) => None,
            Err(_) => {
                preserve_corrupt_backup(backup_path);
                None
            }
        }
    } else {
        None
    };

    if let Some(ref bk) = parsed_backup {
        restore_verb_group(scope, "Directory", &bk.directory)?;
        restore_verb_group(scope, "Drive", &bk.drive)?;
        restore_win_e(scope, &bk.win_e)?;
        if backup_path.exists() {
            fs::remove_file(backup_path)
                .map_err(|e| format!("Failed to remove backup file: {e}"))?;
        }
    } else {
        clean_verb_group_unbacked(scope, "Directory", force)?;
        clean_verb_group_unbacked(scope, "Drive", force)?;
        clean_win_e_unbacked(scope, force)?;
    }

    if scope.notify_shell {
        unsafe {
            SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
        }
    }

    Ok(inspect_default_explorer_status_at(
        scope,
        backup_path,
        current_exe,
    ))
}

struct ParsedRegVerb {
    is_lightcommander: bool,
    default_is_open: bool,
    exe_path: Option<PathBuf>,
}

fn read_verb_command(shell_key: &str, verb: &str) -> Option<ParsedRegVerb> {
    let shell_def = read_reg_value(HKEY_CURRENT_USER, shell_key, "");
    let default_is_open = shell_def
        .value
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case(verb));

    let open_key = format!(r"{shell_key}\{verb}");
    let cmd_key = format!(r"{open_key}\command");
    let cmd_val = read_reg_value(HKEY_CURRENT_USER, &cmd_key, "");
    let managed = read_reg_dword(HKEY_CURRENT_USER, &cmd_key, MANAGED_VALUE_NAME) == Some(1)
        || read_reg_dword(HKEY_CURRENT_USER, &open_key, MANAGED_VALUE_NAME) == Some(1);

    let cmd_str = cmd_val.value.as_deref()?;
    let is_lc = managed || is_lightcommander_shell_command(cmd_str);
    let exe_path = extract_exe_from_command(cmd_str);
    Some(ParsedRegVerb {
        is_lightcommander: is_lc,
        default_is_open,
        exe_path,
    })
}

fn read_clsid_command(cmd_key: &str) -> Option<ParsedRegVerb> {
    let cmd_val = read_reg_value(HKEY_CURRENT_USER, cmd_key, "");
    let managed = read_reg_dword(HKEY_CURRENT_USER, cmd_key, MANAGED_VALUE_NAME) == Some(1);
    let cmd_str = cmd_val.value.as_deref()?;
    let is_lc = managed || is_lightcommander_shell_command(cmd_str);
    let exe_path = extract_exe_from_command(cmd_str);
    Some(ParsedRegVerb {
        is_lightcommander: is_lc,
        default_is_open: true,
        exe_path,
    })
}

fn is_lightcommander_shell_command(cmd: &str) -> bool {
    let lower = cmd.to_ascii_lowercase();
    lower.contains("lightcommander") && lower.contains("--shell-open")
}

fn extract_exe_from_command(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        return Some(PathBuf::from(&rest[..end]));
    }
    let exe_part = trimmed.split_whitespace().next()?;
    if exe_part.is_empty() {
        None
    } else {
        Some(PathBuf::from(exe_part))
    }
}

/// The entries as another program or Windows left them. Our own may still be there without a
/// backup, for example after the settings folder was deleted. They are not an original.
fn capture_backup_snapshot(scope: &RegistryScope, registered_exe: &str) -> DefaultExplorerBackup {
    let is_managed = |command_key: &str| {
        let key = scope.key(command_key);
        read_reg_dword(HKEY_CURRENT_USER, &key, MANAGED_VALUE_NAME) == Some(1)
    };
    let win_e_managed =
        |verb: &str| is_managed(&format!(r"CLSID\{WIN_E_CLSID}\shell\{verb}\command"));
    DefaultExplorerBackup {
        version: 1,
        registered_exe: registered_exe.to_string(),
        directory: without_own_verb(
            capture_verb_group(scope, "Directory"),
            is_managed(r"Directory\shell\open\command"),
        ),
        drive: without_own_verb(
            capture_verb_group(scope, "Drive"),
            is_managed(r"Drive\shell\open\command"),
        ),
        win_e: without_own_win_e(
            capture_win_e(scope),
            win_e_managed("open"),
            win_e_managed("opennewwindow"),
        ),
    }
}

/// `managed` says that our marker is beside the command. That alone is not enough: another program
/// may have replaced the command and left the marker.
fn is_own_command(command: &RegValueBackup, managed: bool) -> bool {
    command.value.as_deref().is_some_and(|cmd| {
        is_lightcommander_shell_command(cmd)
            || managed && cmd.to_ascii_lowercase().contains("--shell-open")
    })
}

/// If the verb is ours, what is left when it is gone. Restoring that removes our entries, so the
/// ones that Windows has for all users apply again.
fn without_own_verb(bk: VerbGroupBackup, managed: bool) -> VerbGroupBackup {
    if !is_own_command(&bk.command_default, managed) {
        return bk;
    }
    // We set "open" as the default verb. Any other was chosen after that.
    let ours = |v: &str| v.eq_ignore_ascii_case("open");
    let shell_default = match bk.shell_default.value.as_deref() {
        Some(verb) if !ours(verb) => bk.shell_default,
        _ => RegValueBackup::default(),
    };
    VerbGroupBackup {
        shell_key_existed: shell_default.exists,
        shell_default,
        ..Default::default()
    }
}

fn without_own_win_e(mut bk: WinEBackup, open: bool, opennewwindow: bool) -> WinEBackup {
    let none = WinEBackup::default();
    let own_open = is_own_command(&bk.open_command_default, open);
    let own_new = is_own_command(&bk.opennewwindow_command_default, opennewwindow);
    if own_open {
        bk.open_key_existed = false;
        bk.open_command_key_existed = false;
        bk.open_command_default = none.open_command_default;
        bk.open_command_delegate_execute = none.open_command_delegate_execute;
    }
    if own_new {
        bk.opennewwindow_key_existed = false;
        bk.opennewwindow_command_key_existed = false;
        bk.opennewwindow_command_default = none.opennewwindow_command_default;
        bk.opennewwindow_command_delegate_execute = none.opennewwindow_command_delegate_execute;
    }
    if own_open || own_new {
        // Restoring removes these only if nothing else is in them.
        bk.clsid_key_existed = false;
        bk.shell_key_existed = false;
    }
    bk
}

fn capture_verb_group(scope: &RegistryScope, class_name: &str) -> VerbGroupBackup {
    let shell_key = scope.key(&format!(r"{class_name}\shell"));
    let open_key = format!(r"{shell_key}\open");
    let cmd_key = format!(r"{open_key}\command");
    VerbGroupBackup {
        shell_key_existed: reg_key_exists(HKEY_CURRENT_USER, &shell_key),
        shell_default: read_reg_value(HKEY_CURRENT_USER, &shell_key, ""),
        open_key_existed: reg_key_exists(HKEY_CURRENT_USER, &open_key),
        open_default: read_reg_value(HKEY_CURRENT_USER, &open_key, ""),
        command_key_existed: reg_key_exists(HKEY_CURRENT_USER, &cmd_key),
        command_default: read_reg_value(HKEY_CURRENT_USER, &cmd_key, ""),
        command_delegate_execute: read_reg_value(HKEY_CURRENT_USER, &cmd_key, "DelegateExecute"),
    }
}

fn capture_win_e(scope: &RegistryScope) -> WinEBackup {
    let clsid_key = scope.key(&format!(r"CLSID\{WIN_E_CLSID}"));
    let shell_key = format!(r"{clsid_key}\shell");
    let open_key = format!(r"{shell_key}\open");
    let open_cmd_key = format!(r"{open_key}\command");
    let new_key = format!(r"{shell_key}\opennewwindow");
    let new_cmd_key = format!(r"{new_key}\command");
    WinEBackup {
        clsid_key_existed: reg_key_exists(HKEY_CURRENT_USER, &clsid_key),
        shell_key_existed: reg_key_exists(HKEY_CURRENT_USER, &shell_key),
        open_key_existed: reg_key_exists(HKEY_CURRENT_USER, &open_key),
        open_command_key_existed: reg_key_exists(HKEY_CURRENT_USER, &open_cmd_key),
        open_command_default: read_reg_value(HKEY_CURRENT_USER, &open_cmd_key, ""),
        open_command_delegate_execute: read_reg_value(
            HKEY_CURRENT_USER,
            &open_cmd_key,
            "DelegateExecute",
        ),
        opennewwindow_key_existed: reg_key_exists(HKEY_CURRENT_USER, &new_key),
        opennewwindow_command_key_existed: reg_key_exists(HKEY_CURRENT_USER, &new_cmd_key),
        opennewwindow_command_default: read_reg_value(HKEY_CURRENT_USER, &new_cmd_key, ""),
        opennewwindow_command_delegate_execute: read_reg_value(
            HKEY_CURRENT_USER,
            &new_cmd_key,
            "DelegateExecute",
        ),
    }
}

fn write_verb_registration(
    scope: &RegistryScope,
    class_name: &str,
    command_line: &str,
) -> Result<(), String> {
    let shell_key = scope.key(&format!(r"{class_name}\shell"));
    let open_key = format!(r"{shell_key}\open");
    let cmd_key = format!(r"{open_key}\command");

    set_reg_string(HKEY_CURRENT_USER, &shell_key, "", "open", REG_SZ)?;
    set_reg_string(HKEY_CURRENT_USER, &open_key, "", "Open", REG_SZ)?;
    set_reg_dword(HKEY_CURRENT_USER, &open_key, MANAGED_VALUE_NAME, 1)?;
    set_reg_string(HKEY_CURRENT_USER, &cmd_key, "", command_line, REG_SZ)?;
    set_reg_string(HKEY_CURRENT_USER, &cmd_key, "DelegateExecute", "", REG_SZ)?;
    set_reg_dword(HKEY_CURRENT_USER, &cmd_key, MANAGED_VALUE_NAME, 1)?;
    Ok(())
}

fn write_win_e_registration(scope: &RegistryScope, command_line: &str) -> Result<(), String> {
    let base = scope.key(&format!(r"CLSID\{WIN_E_CLSID}\shell"));
    for verb in ["opennewwindow", "open"] {
        let cmd_key = format!(r"{base}\{verb}\command");
        set_reg_string(HKEY_CURRENT_USER, &cmd_key, "", command_line, REG_SZ)?;
        set_reg_string(HKEY_CURRENT_USER, &cmd_key, "DelegateExecute", "", REG_SZ)?;
        set_reg_dword(HKEY_CURRENT_USER, &cmd_key, MANAGED_VALUE_NAME, 1)?;
    }
    Ok(())
}

fn restore_verb_group(
    scope: &RegistryScope,
    class_name: &str,
    bk: &VerbGroupBackup,
) -> Result<(), String> {
    let shell_key = scope.key(&format!(r"{class_name}\shell"));
    let open_key = format!(r"{shell_key}\open");
    let cmd_key = format!(r"{open_key}\command");

    if bk.command_key_existed {
        let _ = delete_reg_value(HKEY_CURRENT_USER, &cmd_key, MANAGED_VALUE_NAME);
        restore_reg_value(HKEY_CURRENT_USER, &cmd_key, "", &bk.command_default)?;
        restore_reg_value(
            HKEY_CURRENT_USER,
            &cmd_key,
            "DelegateExecute",
            &bk.command_delegate_execute,
        )?;
    } else {
        delete_reg_key_if_empty_or_tree(HKEY_CURRENT_USER, &cmd_key, true);
    }

    if bk.open_key_existed {
        let _ = delete_reg_value(HKEY_CURRENT_USER, &open_key, MANAGED_VALUE_NAME);
        restore_reg_value(HKEY_CURRENT_USER, &open_key, "", &bk.open_default)?;
    } else {
        let _ = delete_reg_value(HKEY_CURRENT_USER, &open_key, MANAGED_VALUE_NAME);
        let _ = delete_reg_value(HKEY_CURRENT_USER, &open_key, "");
        delete_reg_key_if_empty_or_tree(HKEY_CURRENT_USER, &open_key, false);
    }

    if bk.shell_key_existed {
        restore_reg_value(HKEY_CURRENT_USER, &shell_key, "", &bk.shell_default)?;
    } else {
        let _ = delete_reg_value(HKEY_CURRENT_USER, &shell_key, "");
        delete_reg_key_if_empty_or_tree(HKEY_CURRENT_USER, &shell_key, false);
        let class_key = scope.key(class_name);
        delete_reg_key_if_empty_or_tree(HKEY_CURRENT_USER, &class_key, false);
    }
    Ok(())
}

fn restore_win_e(scope: &RegistryScope, bk: &WinEBackup) -> Result<(), String> {
    let clsid_key = scope.key(&format!(r"CLSID\{WIN_E_CLSID}"));
    let shell_key = format!(r"{clsid_key}\shell");
    let open_key = format!(r"{shell_key}\open");
    let open_cmd_key = format!(r"{open_key}\command");
    let new_key = format!(r"{shell_key}\opennewwindow");
    let new_cmd_key = format!(r"{new_key}\command");

    if bk.opennewwindow_command_key_existed {
        let _ = delete_reg_value(HKEY_CURRENT_USER, &new_cmd_key, MANAGED_VALUE_NAME);
        restore_reg_value(
            HKEY_CURRENT_USER,
            &new_cmd_key,
            "",
            &bk.opennewwindow_command_default,
        )?;
        restore_reg_value(
            HKEY_CURRENT_USER,
            &new_cmd_key,
            "DelegateExecute",
            &bk.opennewwindow_command_delegate_execute,
        )?;
    } else {
        delete_reg_key_if_empty_or_tree(HKEY_CURRENT_USER, &new_cmd_key, true);
    }
    if !bk.opennewwindow_key_existed {
        delete_reg_key_if_empty_or_tree(HKEY_CURRENT_USER, &new_key, false);
    }

    if bk.open_command_key_existed {
        let _ = delete_reg_value(HKEY_CURRENT_USER, &open_cmd_key, MANAGED_VALUE_NAME);
        restore_reg_value(
            HKEY_CURRENT_USER,
            &open_cmd_key,
            "",
            &bk.open_command_default,
        )?;
        restore_reg_value(
            HKEY_CURRENT_USER,
            &open_cmd_key,
            "DelegateExecute",
            &bk.open_command_delegate_execute,
        )?;
    } else {
        delete_reg_key_if_empty_or_tree(HKEY_CURRENT_USER, &open_cmd_key, true);
    }
    if !bk.open_key_existed {
        delete_reg_key_if_empty_or_tree(HKEY_CURRENT_USER, &open_key, false);
    }

    if !bk.shell_key_existed {
        delete_reg_key_if_empty_or_tree(HKEY_CURRENT_USER, &shell_key, false);
    }
    if !bk.clsid_key_existed {
        delete_reg_key_if_empty_or_tree(HKEY_CURRENT_USER, &clsid_key, false);
        let clsid_root = scope.key("CLSID");
        delete_reg_key_if_empty_or_tree(HKEY_CURRENT_USER, &clsid_root, false);
    }
    Ok(())
}

fn clean_verb_group_unbacked(
    scope: &RegistryScope,
    class_name: &str,
    force: bool,
) -> Result<(), String> {
    let shell_key = scope.key(&format!(r"{class_name}\shell"));
    let open_key = format!(r"{shell_key}\open");
    let cmd_key = format!(r"{open_key}\command");

    let cmd_val = read_reg_value(HKEY_CURRENT_USER, &cmd_key, "");
    let cmd_managed = read_reg_dword(HKEY_CURRENT_USER, &cmd_key, MANAGED_VALUE_NAME) == Some(1);
    let open_managed = read_reg_dword(HKEY_CURRENT_USER, &open_key, MANAGED_VALUE_NAME) == Some(1);
    let cmd_is_lc = cmd_val
        .value
        .as_deref()
        .is_some_and(is_lightcommander_shell_command);

    if force || cmd_managed || cmd_is_lc {
        delete_reg_key_if_empty_or_tree(HKEY_CURRENT_USER, &cmd_key, true);
    }
    if force || open_managed || cmd_is_lc {
        let _ = delete_reg_value(HKEY_CURRENT_USER, &open_key, MANAGED_VALUE_NAME);
        let open_def = read_reg_value(HKEY_CURRENT_USER, &open_key, "");
        if force
            || open_def
                .value
                .as_deref()
                .is_some_and(|v| v.eq_ignore_ascii_case("open"))
        {
            let _ = delete_reg_value(HKEY_CURRENT_USER, &open_key, "");
        }
        delete_reg_key_if_empty_or_tree(HKEY_CURRENT_USER, &open_key, false);
    }

    let shell_def = read_reg_value(HKEY_CURRENT_USER, &shell_key, "");
    if force
        || shell_def
            .value
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case("open"))
    {
        let _ = delete_reg_value(HKEY_CURRENT_USER, &shell_key, "");
    }
    delete_reg_key_if_empty_or_tree(HKEY_CURRENT_USER, &shell_key, false);
    let class_key = scope.key(class_name);
    delete_reg_key_if_empty_or_tree(HKEY_CURRENT_USER, &class_key, false);
    Ok(())
}

fn clean_win_e_unbacked(scope: &RegistryScope, force: bool) -> Result<(), String> {
    let clsid_key = scope.key(&format!(r"CLSID\{WIN_E_CLSID}"));
    let shell_key = format!(r"{clsid_key}\shell");
    for verb in ["opennewwindow", "open"] {
        let verb_key = format!(r"{shell_key}\{verb}");
        let cmd_key = format!(r"{verb_key}\command");
        let cmd_val = read_reg_value(HKEY_CURRENT_USER, &cmd_key, "");
        let managed = read_reg_dword(HKEY_CURRENT_USER, &cmd_key, MANAGED_VALUE_NAME) == Some(1);
        let is_lc = cmd_val
            .value
            .as_deref()
            .is_some_and(is_lightcommander_shell_command);
        if force || managed || is_lc {
            delete_reg_key_if_empty_or_tree(HKEY_CURRENT_USER, &cmd_key, true);
            delete_reg_key_if_empty_or_tree(HKEY_CURRENT_USER, &verb_key, false);
        }
    }
    delete_reg_key_if_empty_or_tree(HKEY_CURRENT_USER, &shell_key, false);
    delete_reg_key_if_empty_or_tree(HKEY_CURRENT_USER, &clsid_key, false);
    let clsid_root = scope.key("CLSID");
    delete_reg_key_if_empty_or_tree(HKEY_CURRENT_USER, &clsid_root, false);
    Ok(())
}

fn write_backup_atomic(path: &Path, backup: &DefaultExplorerBackup) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("Create backup dir: {e}"))?;
    }
    let json = serde_json::to_string_pretty(backup).map_err(|e| e.to_string())?;
    let tmp_path = path.with_file_name(format!(
        "default-explorer-backup.json.tmp.{}",
        std::process::id()
    ));
    {
        let mut f = fs::File::create(&tmp_path).map_err(|e| format!("Create temp backup: {e}"))?;
        f.write_all(json.as_bytes())
            .map_err(|e| format!("Write temp backup: {e}"))?;
        f.sync_all()
            .map_err(|e| format!("Flush temp backup: {e}"))?;
    }
    let tmp_w = WidePath::from_os_str(tmp_path.as_os_str()).to_wide_z();
    let dst_w = WidePath::from_os_str(path.as_os_str()).to_wide_z();
    let res = unsafe {
        MoveFileExW(
            PCWSTR(tmp_w.as_ptr()),
            PCWSTR(dst_w.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Atomic replace backup failed: {e}"));
    }
    Ok(())
}

fn read_backup_if_valid(path: &Path) -> Result<Option<DefaultExplorerBackup>, String> {
    let meta = fs::metadata(path).map_err(|e| e.to_string())?;
    if meta.len() > MAX_BACKUP_BYTES {
        return Err("Backup file exceeded size limit.".to_string());
    }
    let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let clean = raw.trim_start_matches('\u{FEFF}');
    let parsed: DefaultExplorerBackup =
        serde_json::from_str(clean).map_err(|e| format!("Invalid backup JSON: {e}"))?;
    // Up to version 0.11.2 a backup could contain our own commands.
    Ok(Some(DefaultExplorerBackup {
        directory: without_own_verb(parsed.directory, false),
        drive: without_own_verb(parsed.drive, false),
        win_e: without_own_win_e(parsed.win_e, false, false),
        ..parsed
    }))
}

fn preserve_corrupt_backup(path: &Path) {
    let corrupt_path = path.with_extension("json.corrupt");
    if !corrupt_path.exists() {
        let _ = fs::copy(path, &corrupt_path);
    }
}

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn reg_key_exists(root: HKEY, subkey: &str) -> bool {
    let sub_w = wide_z(subkey);
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(root, PCWSTR(sub_w.as_ptr()), Some(0), KEY_READ, &mut hkey).is_ok() {
            let _ = RegCloseKey(hkey);
            true
        } else {
            false
        }
    }
}

fn read_reg_value(root: HKEY, subkey: &str, value_name: &str) -> RegValueBackup {
    let sub_w = wide_z(subkey);
    let val_w = wide_z(value_name);
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            root,
            PCWSTR(sub_w.as_ptr()),
            Some(0),
            KEY_QUERY_VALUE,
            &mut hkey,
        )
        .is_err()
        {
            return RegValueBackup::default();
        }
        let mut bytes: u32 = 0;
        let mut kind = REG_VALUE_TYPE(0);
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
        let err = RegGetValueW(
            hkey,
            None,
            PCWSTR(val_w.as_ptr()),
            flags,
            Some(&mut kind),
            None,
            Some(&mut bytes),
        );
        if err.is_err() || bytes > 64 * 1024 {
            let _ = RegCloseKey(hkey);
            return RegValueBackup::default();
        }
        let kind_str = if kind == REG_EXPAND_SZ {
            "REG_EXPAND_SZ"
        } else {
            "REG_SZ"
        };
        if bytes == 0 {
            let _ = RegCloseKey(hkey);
            return RegValueBackup {
                exists: true,
                kind: Some(kind_str.to_string()),
                value: Some(String::new()),
            };
        }
        let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
        let err = RegGetValueW(
            hkey,
            None,
            PCWSTR(val_w.as_ptr()),
            flags,
            Some(&mut kind),
            Some(buf.as_mut_ptr() as *mut c_void),
            Some(&mut bytes),
        );
        let _ = RegCloseKey(hkey);
        if err.is_err() {
            return RegValueBackup::default();
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        RegValueBackup {
            exists: true,
            kind: Some(kind_str.to_string()),
            value: Some(String::from_utf16_lossy(&buf[..end])),
        }
    }
}

fn read_reg_dword(root: HKEY, subkey: &str, value_name: &str) -> Option<u32> {
    let sub_w = wide_z(subkey);
    let val_w = wide_z(value_name);
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            root,
            PCWSTR(sub_w.as_ptr()),
            Some(0),
            KEY_QUERY_VALUE,
            &mut hkey,
        )
        .is_err()
        {
            return None;
        }
        let mut val: u32 = 0;
        let mut bytes: u32 = std::mem::size_of::<u32>() as u32;
        let err = RegGetValueW(
            hkey,
            None,
            PCWSTR(val_w.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut val as *mut u32 as *mut c_void),
            Some(&mut bytes),
        );
        let _ = RegCloseKey(hkey);
        if err.is_ok() { Some(val) } else { None }
    }
}

fn set_reg_string(
    root: HKEY,
    subkey: &str,
    value_name: &str,
    value: &str,
    kind: REG_VALUE_TYPE,
) -> Result<(), String> {
    let sub_w = wide_z(subkey);
    let val_w = wide_z(value_name);
    let data_w = wide_z(value);
    let bytes =
        unsafe { std::slice::from_raw_parts(data_w.as_ptr() as *const u8, data_w.len() * 2) };
    unsafe {
        let mut hkey = HKEY::default();
        let err = RegCreateKeyExW(
            root,
            PCWSTR(sub_w.as_ptr()),
            Some(0),
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        );
        if err.is_err() {
            return Err(format!(
                "Failed to open/create registry key '{subkey}': {err:?}"
            ));
        }
        let set_err = RegSetValueExW(hkey, PCWSTR(val_w.as_ptr()), Some(0), kind, Some(bytes));
        let _ = RegCloseKey(hkey);
        if set_err.is_err() {
            return Err(format!(
                "Failed to write registry value '{subkey}\\{value_name}': {set_err:?}"
            ));
        }
    }
    Ok(())
}

fn set_reg_dword(root: HKEY, subkey: &str, value_name: &str, value: u32) -> Result<(), String> {
    let sub_w = wide_z(subkey);
    let val_w = wide_z(value_name);
    let bytes = value.to_le_bytes();
    unsafe {
        let mut hkey = HKEY::default();
        let err = RegCreateKeyExW(
            root,
            PCWSTR(sub_w.as_ptr()),
            Some(0),
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        );
        if err.is_err() {
            return Err(format!(
                "Failed to open/create registry key '{subkey}': {err:?}"
            ));
        }
        let set_err = RegSetValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            Some(0),
            REG_DWORD,
            Some(&bytes),
        );
        let _ = RegCloseKey(hkey);
        if set_err.is_err() {
            return Err(format!(
                "Failed to write DWORD '{subkey}\\{value_name}': {set_err:?}"
            ));
        }
    }
    Ok(())
}

fn restore_reg_value(
    root: HKEY,
    subkey: &str,
    value_name: &str,
    bk: &RegValueBackup,
) -> Result<(), String> {
    if bk.exists {
        let kind = match bk.kind.as_deref() {
            Some("REG_EXPAND_SZ") => REG_EXPAND_SZ,
            _ => REG_SZ,
        };
        set_reg_string(
            root,
            subkey,
            value_name,
            bk.value.as_deref().unwrap_or(""),
            kind,
        )
    } else {
        delete_reg_value(root, subkey, value_name)
    }
}

fn delete_reg_value(root: HKEY, subkey: &str, value_name: &str) -> Result<(), String> {
    let sub_w = wide_z(subkey);
    let val_w = wide_z(value_name);
    unsafe {
        let mut hkey = HKEY::default();
        let err = RegOpenKeyExW(
            root,
            PCWSTR(sub_w.as_ptr()),
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        );
        if err == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if err.is_err() {
            return Err(format!("Failed to open registry key '{subkey}': {err:?}"));
        }
        let del_err = RegDeleteValueW(hkey, PCWSTR(val_w.as_ptr()));
        let _ = RegCloseKey(hkey);
        if del_err.is_err() && del_err != ERROR_FILE_NOT_FOUND {
            return Err(format!(
                "Failed to delete registry value '{subkey}\\{value_name}': {del_err:?}"
            ));
        }
    }
    Ok(())
}

fn delete_reg_key_if_empty_or_tree(root: HKEY, subkey: &str, delete_tree: bool) {
    let sub_w = wide_z(subkey);
    unsafe {
        if delete_tree {
            let _ = RegDeleteTreeW(root, PCWSTR(sub_w.as_ptr()));
            return;
        }
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(root, PCWSTR(sub_w.as_ptr()), Some(0), KEY_READ, &mut hkey).is_err() {
            return;
        }
        let mut sub_count: u32 = 0;
        let mut val_count: u32 = 0;
        let ok = RegQueryInfoKeyW(
            hkey,
            None,
            None,
            None,
            Some(&mut sub_count),
            None,
            None,
            Some(&mut val_count),
            None,
            None,
            None,
            None,
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if ok && sub_count == 0 && val_count == 0 {
            let _ = RegDeleteKeyW(root, PCWSTR(sub_w.as_ptr()));
        }
    }
}

fn strip_extended_prefix_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.into_owned()
    }
}

fn paths_equal_ci(a: &Path, b: &Path) -> bool {
    let na = fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let nb = fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    strip_extended_prefix_path(&na).eq_ignore_ascii_case(&strip_extended_prefix_path(&nb))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellOpenDecision {
    OpenInLightCommander {
        location: Option<Location>,
        select_entry: Option<EntryKey>,
    },
    FallbackToExplorer {
        raw_arg: String,
    },
}

pub fn sanitize_shell_open_arg(raw: &str) -> String {
    let mut s = raw.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        s = &s[1..s.len() - 1];
    }
    // Windows Shell expands `"%1"` on drive roots `C:\` into `"C:\"` which CommandLineToArgvW
    // parses as `C:"` (or `C:\Folder"` if an external path ends with a backslash).
    let trimmed_quote = s.trim_end_matches('"').trim();
    let bytes = trimmed_quote.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        format!("{}:\\", (bytes[0] as char).to_ascii_uppercase())
    } else {
        trimmed_quote.to_string()
    }
}

pub fn classify_shell_open_target(raw: Option<&str>, cwd: &Path) -> ShellOpenDecision {
    let Some(raw_str) = raw else {
        return ShellOpenDecision::OpenInLightCommander {
            location: None,
            select_entry: None,
        };
    };
    let trimmed = raw_str.trim();
    if trimmed.is_empty() {
        return ShellOpenDecision::OpenInLightCommander {
            location: None,
            select_entry: None,
        };
    }

    let cleaned = sanitize_shell_open_arg(trimmed);
    if cleaned.is_empty() {
        return ShellOpenDecision::OpenInLightCommander {
            location: None,
            select_entry: None,
        };
    }

    let lower = cleaned.to_ascii_lowercase();
    if lower == "this pc"
        || lower == "::{20d04fe0-3aea-1069-a2d8-08002b30309d}"
        || lower == "shell:::{20d04fe0-3aea-1069-a2d8-08002b30309d}"
    {
        return ShellOpenDecision::OpenInLightCommander {
            location: Some(Location::ThisPc),
            select_entry: None,
        };
    }

    if lower == "recycle bin"
        || lower == "::{645ff040-5081-101b-9f08-00aa002f954e}"
        || lower == "shell:::{645ff040-5081-101b-9f08-00aa002f954e}"
        || lower == "shell:recyclebinfolder"
    {
        return ShellOpenDecision::OpenInLightCommander {
            location: Some(Location::RecycleBin),
            select_entry: None,
        };
    }

    if lower.starts_with("::{")
        || lower.starts_with("shell:")
        || lower.starts_with("ms-")
        || lower.starts_with("search-ms:")
        || lower.contains("://")
    {
        return ShellOpenDecision::FallbackToExplorer {
            raw_arg: trimmed.to_string(),
        };
    }

    match resolve_cli_path(&cleaned, cwd) {
        Ok(wp) => {
            let ext = wp.to_extended_wide_z();
            let attrs = unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) };
            if attrs != INVALID_FILE_ATTRIBUTES
                && (attrs & FILE_ATTRIBUTE_DIRECTORY.0) == 0
                && let Some(parent) = wp.parent()
            {
                ShellOpenDecision::OpenInLightCommander {
                    location: Some(Location::FsPath(parent)),
                    select_entry: Some(EntryKey::from_slice(wp.file_name_u16())),
                }
            } else {
                ShellOpenDecision::OpenInLightCommander {
                    location: Some(Location::FsPath(wp)),
                    select_entry: None,
                }
            }
        }
        Err(_) => ShellOpenDecision::FallbackToExplorer {
            raw_arg: trimmed.to_string(),
        },
    }
}

pub fn spawn_windows_explorer_raw(raw_arg: &str) -> Result<(), String> {
    let explorer = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .map(|root| root.join("explorer.exe"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows\explorer.exe"));
    let mut cmd = std::process::Command::new(explorer);
    if !raw_arg.trim().is_empty() {
        cmd.arg(raw_arg);
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to open Windows File Explorer: {e}"))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "path")]
pub enum ExternalOpenTarget {
    DefaultStartup,
    ThisPc,
    RecycleBin,
    FsPath(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalOpenPayload {
    pub target: ExternalOpenTarget,
    pub select_name: Option<String>,
}

pub fn encode_external_open_payload(
    location: Option<&Location>,
    select_entry: Option<&EntryKey>,
) -> Option<Vec<u8>> {
    let target = match location {
        None => ExternalOpenTarget::DefaultStartup,
        Some(Location::ThisPc) => ExternalOpenTarget::ThisPc,
        Some(Location::RecycleBin) => ExternalOpenTarget::RecycleBin,
        Some(Location::FsPath(wp)) => ExternalOpenTarget::FsPath(wp.to_string_lossy()),
        Some(Location::Archive { archive, .. }) => match archive.parent() {
            Some(parent) => ExternalOpenTarget::FsPath(parent.to_string_lossy()),
            None => ExternalOpenTarget::ThisPc,
        },
    };
    let select_name = select_entry.map(|k| String::from_utf16_lossy(k.as_slice()));
    let payload = ExternalOpenPayload {
        target,
        select_name,
    };
    serde_json::to_vec(&payload).ok()
}

pub fn decode_external_open_copydata(
    cds: &COPYDATASTRUCT,
) -> Option<(Option<Location>, Option<EntryKey>)> {
    if cds.dwData != LC_COPYDATA_OPEN_V1
        || cds.lpData.is_null()
        || cds.cbData == 0
        || cds.cbData as usize > MAX_COPYDATA_BYTES
    {
        return None;
    }
    let slice = unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) };
    let payload: ExternalOpenPayload = serde_json::from_slice(slice).ok()?;
    let loc = match payload.target {
        ExternalOpenTarget::DefaultStartup => None,
        ExternalOpenTarget::ThisPc => Some(Location::ThisPc),
        ExternalOpenTarget::RecycleBin => Some(Location::RecycleBin),
        ExternalOpenTarget::FsPath(s) => Some(Location::FsPath(WidePath::from_str_lossless(&s))),
    };
    let select_entry = payload.select_name.map(|name| {
        let u16s: Vec<u16> = name.encode_utf16().collect();
        EntryKey::from_slice(&u16s)
    });
    Some((loc, select_entry))
}

struct EnumTargetMatch {
    self_pid: u32,
    target_class: Vec<u16>,
    bench_prop: Vec<u16>,
    found_hwnd: HWND,
    found_pid: u32,
}

unsafe extern "system" fn enum_lightcommander_wnd(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam.0 as *mut EnumTargetMatch) };
    if !unsafe { IsWindowVisible(hwnd).as_bool() } {
        return BOOL(1);
    }
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 || pid == ctx.self_pid {
        return BOOL(1);
    }
    let mut cls_buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut cls_buf) };
    if len <= 0 {
        return BOOL(1);
    }
    let target_no_z = &ctx.target_class[..ctx.target_class.len().saturating_sub(1)];
    if &cls_buf[..len as usize] != target_no_z {
        return BOOL(1);
    }
    let prop = unsafe { GetPropW(hwnd, PCWSTR(ctx.bench_prop.as_ptr())) };
    if !prop.is_invalid() && !prop.0.is_null() {
        return BOOL(1);
    }
    ctx.found_hwnd = hwnd;
    ctx.found_pid = pid;
    BOOL(0)
}

pub fn try_handoff_to_existing_window(
    location: Option<&Location>,
    select_entry: Option<&EntryKey>,
) -> bool {
    let Some(bytes) = encode_external_open_payload(location, select_entry) else {
        return false;
    };
    let mut ctx = EnumTargetMatch {
        self_pid: std::process::id(),
        target_class: wide_z(MAIN_WND_CLASS_NAME),
        bench_prop: wide_z(PROP_IS_BENCH_OR_TEST),
        found_hwnd: HWND::default(),
        found_pid: 0,
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_lightcommander_wnd),
            LPARAM(&mut ctx as *mut EnumTargetMatch as isize),
        );
    }
    if ctx.found_hwnd.0.is_null() || ctx.found_pid == 0 {
        return false;
    }

    unsafe {
        let _ = AllowSetForegroundWindow(ctx.found_pid);
    }

    let cds = COPYDATASTRUCT {
        dwData: LC_COPYDATA_OPEN_V1,
        cbData: bytes.len() as u32,
        lpData: bytes.as_ptr() as *mut c_void,
    };
    let mut result: usize = 0;
    let ok = unsafe {
        SendMessageTimeoutW(
            ctx.found_hwnd,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&cds as *const COPYDATASTRUCT as isize),
            SMTO_ABORTIFHUNG | SMTO_NORMAL,
            2_000,
            Some(&mut result),
        )
    };
    ok.0 != 0 && result == 1
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct UnpinPayload {
    path: String,
}

pub fn decode_unpin_copydata(cds: &COPYDATASTRUCT) -> Option<String> {
    if cds.dwData != LC_COPYDATA_UNPIN_V1
        || cds.lpData.is_null()
        || cds.cbData == 0
        || cds.cbData as usize > MAX_COPYDATA_BYTES
    {
        return None;
    }
    let slice = unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) };
    let payload: UnpinPayload = serde_json::from_slice(slice).ok()?;
    let path = crate::shell::jumplist::normalize_jump_path(&payload.path);
    if path.is_empty() { None } else { Some(path) }
}

pub fn try_handoff_unpin(path: &WidePath) -> bool {
    let payload = UnpinPayload {
        path: path.to_string_lossy(),
    };
    let Ok(bytes) = serde_json::to_vec(&payload) else {
        return false;
    };
    if bytes.len() > MAX_COPYDATA_BYTES {
        return false;
    }
    let mut ctx = EnumTargetMatch {
        self_pid: std::process::id(),
        target_class: wide_z(MAIN_WND_CLASS_NAME),
        bench_prop: wide_z(PROP_IS_BENCH_OR_TEST),
        found_hwnd: HWND::default(),
        found_pid: 0,
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_lightcommander_wnd),
            LPARAM(&mut ctx as *mut EnumTargetMatch as isize),
        );
    }
    if ctx.found_hwnd.0.is_null() {
        return false;
    }
    let cds = COPYDATASTRUCT {
        dwData: LC_COPYDATA_UNPIN_V1,
        cbData: bytes.len() as u32,
        lpData: bytes.as_ptr() as *mut c_void,
    };
    let mut result: usize = 0;
    let ok = unsafe {
        SendMessageTimeoutW(
            ctx.found_hwnd,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&cds as *const COPYDATASTRUCT as isize),
            SMTO_ABORTIFHUNG | SMTO_NORMAL,
            2_000,
            Some(&mut result),
        )
    };
    ok.0 != 0 && result == 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::qpc_now;

    struct TestRegRoot {
        root_key: String,
        scope: RegistryScope,
        temp_dir: PathBuf,
    }

    impl TestRegRoot {
        fn new(label: &str) -> Self {
            let tag = format!("{label}-{}-{}", std::process::id(), qpc_now());
            let root_key = format!(r"Software\LightCommanderTest\{tag}");
            let classes_root = format!(r"{root_key}\Classes");
            let temp_dir = std::env::temp_dir().join(format!("lc-defexp-{tag}"));
            let _ = fs::remove_dir_all(&temp_dir);
            fs::create_dir_all(&temp_dir).unwrap();
            Self {
                root_key,
                scope: RegistryScope::for_test(classes_root),
                temp_dir,
            }
        }

        fn backup_path(&self) -> PathBuf {
            self.temp_dir.join("default-explorer-backup.json")
        }
    }

    impl Drop for TestRegRoot {
        fn drop(&mut self) {
            let w = wide_z(&self.root_key);
            unsafe {
                let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(w.as_ptr()));
            }
            let _ = fs::remove_dir_all(&self.temp_dir);
        }
    }

    #[test]
    fn sanitize_and_classify_shell_open_targets() {
        let cwd = Path::new(r"C:\");
        assert_eq!(sanitize_shell_open_arg(r#"C:""#), r"C:\");
        assert_eq!(sanitize_shell_open_arg(r#""C:\""#), r"C:\");
        assert_eq!(
            sanitize_shell_open_arg(r#"C:\Users\Alex""#),
            r"C:\Users\Alex"
        );
        assert_eq!(
            sanitize_shell_open_arg(r#"\\server\share""#),
            r"\\server\share"
        );

        assert_eq!(
            classify_shell_open_target(None, cwd),
            ShellOpenDecision::OpenInLightCommander {
                location: None,
                select_entry: None
            }
        );
        assert_eq!(
            classify_shell_open_target(Some("   "), cwd),
            ShellOpenDecision::OpenInLightCommander {
                location: None,
                select_entry: None
            }
        );
        assert_eq!(
            classify_shell_open_target(Some("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"), cwd),
            ShellOpenDecision::OpenInLightCommander {
                location: Some(Location::ThisPc),
                select_entry: None
            }
        );
        assert_eq!(
            classify_shell_open_target(Some("shell:::{20d04fe0-3aea-1069-a2d8-08002b30309d}"), cwd),
            ShellOpenDecision::OpenInLightCommander {
                location: Some(Location::ThisPc),
                select_entry: None
            }
        );

        // Recycle Bin targets open directly inside LightCommander
        for recycle_target in [
            "::{645FF040-5081-101B-9F08-00AA002F954E}",
            "shell:::{645ff040-5081-101b-9f08-00aa002f954e}",
            "shell:RecycleBinFolder",
        ] {
            assert_eq!(
                classify_shell_open_target(Some(recycle_target), cwd),
                ShellOpenDecision::OpenInLightCommander {
                    location: Some(Location::RecycleBin),
                    select_entry: None
                }
            );
        }

        // Other virtual shell folders must fall back to Explorer
        for virtual_target in [
            "::{26EE0668-A00A-44D7-9371-BEB064C98683}", // Control Panel
            "shell:AppsFolder",
            "ms-settings:defaultapps",
        ] {
            assert_eq!(
                classify_shell_open_target(Some(virtual_target), cwd),
                ShellOpenDecision::FallbackToExplorer {
                    raw_arg: virtual_target.to_string()
                }
            );
        }

        // Real directory and file handling
        let temp_dir =
            std::env::temp_dir().join(format!("lc-shellopen-{}-{}", std::process::id(), qpc_now()));
        fs::create_dir_all(&temp_dir).unwrap();
        let temp_file = temp_dir.join("hello.txt");
        fs::write(&temp_file, b"hi").unwrap();

        let dir_with_stray_quote = format!(r#"{}""#, temp_dir.to_string_lossy());
        assert_eq!(
            classify_shell_open_target(Some(&dir_with_stray_quote), cwd),
            ShellOpenDecision::OpenInLightCommander {
                location: Some(Location::FsPath(WidePath::from_os_str(
                    temp_dir.as_os_str()
                ))),
                select_entry: None
            }
        );

        assert_eq!(
            classify_shell_open_target(Some(&temp_file.to_string_lossy()), cwd),
            ShellOpenDecision::OpenInLightCommander {
                location: Some(Location::FsPath(WidePath::from_os_str(
                    temp_dir.as_os_str()
                ))),
                select_entry: Some(EntryKey::from_slice(
                    &"hello.txt".encode_utf16().collect::<Vec<u16>>()
                ))
            }
        );

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn copydata_payload_round_trip_and_guards() {
        let loc = Location::FsPath(WidePath::from_str_lossless(r"C:\Users\Alex\Projects"));
        let key = EntryKey::from_slice(&"readme.md".encode_utf16().collect::<Vec<u16>>());
        let bytes = encode_external_open_payload(Some(&loc), Some(&key)).unwrap();

        let cds = COPYDATASTRUCT {
            dwData: LC_COPYDATA_OPEN_V1,
            cbData: bytes.len() as u32,
            lpData: bytes.as_ptr() as *mut c_void,
        };
        assert_eq!(
            decode_external_open_copydata(&cds),
            Some((Some(loc), Some(key)))
        );

        let bad_tag = COPYDATASTRUCT {
            dwData: 0x1234,
            cbData: bytes.len() as u32,
            lpData: bytes.as_ptr() as *mut c_void,
        };
        assert!(decode_external_open_copydata(&bad_tag).is_none());

        let too_big = COPYDATASTRUCT {
            dwData: LC_COPYDATA_OPEN_V1,
            cbData: (MAX_COPYDATA_BYTES + 1) as u32,
            lpData: bytes.as_ptr() as *mut c_void,
        };
        assert!(decode_external_open_copydata(&too_big).is_none());
    }

    #[test]
    fn registry_register_update_and_restore_preserves_siblings() {
        let env = TestRegRoot::new("preserve");
        let exe = std::env::current_exe().unwrap();
        let bk_path = env.backup_path();

        // Pre-seed sibling shell entries and an existing Directory\shell default + open\command
        let dir_sibling = env.scope.key(r"Directory\shell\Cursor\command");
        set_reg_string(
            HKEY_CURRENT_USER,
            &dir_sibling,
            "",
            r#""C:\Cursor\Cursor.exe" "%V""#,
            REG_SZ,
        )
        .unwrap();
        let dir_shell = env.scope.key(r"Directory\shell");
        set_reg_string(HKEY_CURRENT_USER, &dir_shell, "", "CustomVerb", REG_SZ).unwrap();
        let dir_open_cmd = env.scope.key(r"Directory\shell\open\command");
        set_reg_string(
            HKEY_CURRENT_USER,
            &dir_open_cmd,
            "",
            r#"%SystemRoot%\Explorer.exe "%1""#,
            REG_EXPAND_SZ,
        )
        .unwrap();
        set_reg_string(
            HKEY_CURRENT_USER,
            &dir_open_cmd,
            "DelegateExecute",
            "{11111111-1111-1111-1111-111111111111}",
            REG_SZ,
        )
        .unwrap();

        let drive_sibling = env.scope.key(r"Drive\shell\Cursor\command");
        set_reg_string(
            HKEY_CURRENT_USER,
            &drive_sibling,
            "",
            r#""C:\Cursor\Cursor.exe" "%V""#,
            REG_SZ,
        )
        .unwrap();

        // 1. Register with Win+E
        let st1 = register_default_explorer_at(
            &env.scope,
            &bk_path,
            &exe,
            DefaultExplorerOptions {
                include_win_e: true,
            },
        )
        .unwrap();
        assert!(st1.directory_registered);
        assert!(st1.drive_registered);
        assert!(st1.win_e_registered);
        assert!(st1.registered_exe_matches_current);
        assert!(st1.backup_present);

        // Verify DelegateExecute was cleared to "" so Windows runs our command
        let dir_de = read_reg_value(HKEY_CURRENT_USER, &dir_open_cmd, "DelegateExecute");
        assert!(dir_de.exists);
        assert_eq!(dir_de.value.as_deref(), Some(""));

        // 2. Re-register without Win+E: original backup must NOT be clobbered, Win+E must be cleaned
        let st2 = register_default_explorer_at(
            &env.scope,
            &bk_path,
            &exe,
            DefaultExplorerOptions {
                include_win_e: false,
            },
        )
        .unwrap();
        assert!(st2.directory_registered);
        assert!(st2.drive_registered);
        assert!(!st2.win_e_registered);
        let parsed_bk = read_backup_if_valid(&bk_path).unwrap().unwrap();
        assert_eq!(
            parsed_bk.directory.shell_default.value.as_deref(),
            Some("CustomVerb")
        );

        // 3. Restore: original Directory\shell values & DelegateExecute return, siblings intact, backup removed
        let st3 = restore_default_explorer_at(&env.scope, &bk_path, &exe, false).unwrap();
        assert!(!st3.has_any_registration());
        assert!(!st3.backup_present);
        assert_eq!(
            read_reg_value(HKEY_CURRENT_USER, &dir_shell, "")
                .value
                .as_deref(),
            Some("CustomVerb")
        );
        let restored_cmd = read_reg_value(HKEY_CURRENT_USER, &dir_open_cmd, "");
        assert_eq!(restored_cmd.kind.as_deref(), Some("REG_EXPAND_SZ"));
        assert_eq!(
            restored_cmd.value.as_deref(),
            Some(r#"%SystemRoot%\Explorer.exe "%1""#)
        );
        assert_eq!(
            read_reg_value(HKEY_CURRENT_USER, &dir_open_cmd, "DelegateExecute")
                .value
                .as_deref(),
            Some("{11111111-1111-1111-1111-111111111111}")
        );
        assert!(reg_key_exists(HKEY_CURRENT_USER, &dir_sibling));
        assert!(reg_key_exists(HKEY_CURRENT_USER, &drive_sibling));
        assert!(!reg_key_exists(
            HKEY_CURRENT_USER,
            &env.scope.key(r"Drive\shell\open")
        ));
    }

    #[test]
    fn bl088_our_own_commands_are_never_the_original() {
        let value = |v: &str| RegValueBackup {
            exists: true,
            kind: Some("REG_SZ".into()),
            value: Some(v.into()),
        };
        let verb = |shell_default: &str, command: &str| VerbGroupBackup {
            shell_key_existed: true,
            shell_default: value(shell_default),
            open_key_existed: true,
            open_default: value("Open"),
            command_key_existed: true,
            command_default: value(command),
            command_delegate_execute: value(""),
        };
        let own = r#""C:\Apps\LightCommander.exe" --shell-open "%1""#;
        let renamed = r#""C:\Apps\lc.exe" --shell-open "%1""#;
        let other = r#""C:\Other\fm.exe" "%1""#;

        // Nothing of ours is kept, so restoring removes the entries and Windows' own apply.
        let nothing = VerbGroupBackup::default();
        assert_eq!(without_own_verb(verb("open", own), false), nothing);
        assert_eq!(without_own_verb(verb("open", renamed), true), nothing);
        // What the user chose after us is kept.
        let chosen = without_own_verb(verb("Cursor", own), true);
        assert_eq!(chosen.shell_default, value("Cursor"));
        assert!(chosen.shell_key_existed && !chosen.command_key_existed);
        // A program that replaced our command is an original, also with our marker beside it.
        for managed in [false, true] {
            let bk = verb("open", other);
            assert_eq!(without_own_verb(bk.clone(), managed), bk);
        }

        let win_e = |open: &str, new: &str| WinEBackup {
            clsid_key_existed: true,
            shell_key_existed: true,
            open_key_existed: true,
            open_command_key_existed: true,
            open_command_default: value(open),
            open_command_delegate_execute: value(""),
            opennewwindow_key_existed: true,
            opennewwindow_command_key_existed: true,
            opennewwindow_command_default: value(new),
            opennewwindow_command_delegate_execute: value(""),
        };
        let nothing = WinEBackup::default();
        assert_eq!(without_own_win_e(win_e(own, own), false, false), nothing);
        let half = without_own_win_e(win_e(other, own), false, false);
        assert_eq!(half.open_command_default, value(other));
        assert!(half.open_command_key_existed && !half.opennewwindow_key_existed);
        assert_eq!(
            without_own_win_e(win_e(other, other), true, true),
            win_e(other, other)
        );

        // A backup that an older version wrote with our own commands in it is healed.
        let dir = std::env::temp_dir().join(format!("lc-own-backup-{}", qpc_now()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("backup.json");
        let bad = DefaultExplorerBackup {
            version: 1,
            registered_exe: "x".into(),
            directory: verb("open", own),
            drive: verb("open", other),
            win_e: win_e(own, own),
        };
        write_backup_atomic(&path, &bad).unwrap();
        let read = read_backup_if_valid(&path).unwrap().unwrap();
        assert_eq!(read.directory, VerbGroupBackup::default());
        assert_eq!(read.drive, bad.drive);
        assert_eq!(read.win_e, nothing);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn emergency_restore_without_backup_cleans_managed_entries_only() {
        let env = TestRegRoot::new("emergency");
        let exe = std::env::current_exe().unwrap();
        let bk_path = env.backup_path();

        let dir_sibling = env.scope.key(r"Directory\shell\Sibling\command");
        set_reg_string(HKEY_CURRENT_USER, &dir_sibling, "", "keep.exe", REG_SZ).unwrap();

        register_default_explorer_at(
            &env.scope,
            &bk_path,
            &exe,
            DefaultExplorerOptions {
                include_win_e: true,
            },
        )
        .unwrap();
        fs::remove_file(&bk_path).unwrap();

        let st = restore_default_explorer_at(&env.scope, &bk_path, &exe, false).unwrap();
        assert!(!st.has_any_registration());
        assert!(reg_key_exists(HKEY_CURRENT_USER, &dir_sibling));
        assert!(!reg_key_exists(
            HKEY_CURRENT_USER,
            &env.scope.key(&format!(r"CLSID\{WIN_E_CLSID}"))
        ));
    }
}
