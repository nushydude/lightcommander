use crate::model::location::WidePath;
use crate::model::sort::{SortColumn, SortDirection, SortSpec};
use crate::update::UpdateChannel;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, RECT, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MonitorFromRect, MonitorFromWindow,
};
use windows::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_READ, REG_DWORD, REG_VALUE_TYPE, RRF_RT_REG_DWORD, RegCloseKey,
    RegGetValueW, RegOpenKeyExW,
};
use windows::Win32::System::SystemInformation::GetSystemTime;
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsIconic, IsWindow};
use windows::core::PCWSTR;

const MAX_SETTINGS_BYTES: u64 = 256 * 1024;
const SETTINGS_MUTEX_NAME: &str = "Local\\LightCommander.SettingsLock\0";
pub const MAX_FOLDER_SORTS: usize = 64;
/// Dated backups of damaged settings files that are kept.
const MAX_BACKUPS: usize = 5;
/// A save waits this long for further changes, but never longer than `SAVE_MAX_DELAY` in total.
const SAVE_DEBOUNCE: Duration = Duration::from_millis(300);
const SAVE_MAX_DELAY: Duration = Duration::from_secs(2);
/// Pauses before a failed save is repeated. They stay short because a late retry would replace a
/// newer choice that another window saved in the meantime.
const SAVE_RETRY_FIRST: Duration = Duration::from_secs(1);
const SAVE_RETRY: Duration = Duration::from_secs(2);
/// While a caller waits in `flush`, failed saves are repeated quickly, but only this often.
const FLUSH_RETRY: Duration = Duration::from_millis(200);
const FLUSH_ATTEMPTS: u32 = 5;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PinEntry {
    pub label: String,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowPlacementSettings {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub maximized: bool,
}

impl Default for WindowPlacementSettings {
    fn default() -> Self {
        Self {
            x: i32::MIN,
            y: i32::MIN,
            width: 1080,
            height: 570,
            maximized: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum EverythingMode {
    #[default]
    Auto,
    Custom,
    Disabled,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FolderViewMode {
    #[default]
    Detailed,
    List,
    SmallIcons,
    Thumbnails,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub version: u32,
    pub placement: WindowPlacementSettings,
    pub pins: Vec<PinEntry>,
    pub pins_seeded: bool,
    /// The pins this window added by itself on its first run. Not written to the file.
    #[serde(skip)]
    pub first_run_pins: Vec<PinEntry>,
    pub nav_pane_visible: bool,
    pub nav_pane_width_dip: i32,
    pub compact_rows: bool,
    pub view_mode: FolderViewMode,
    pub show_hidden: bool,
    #[serde(default)]
    pub show_protected_system: bool,
    #[serde(default)]
    pub confirm_recycle_delete: bool,
    #[serde(default)]
    pub sync_tree_to_folder: bool,
    /// Offer to open the folder whose path is on the clipboard when the window gets the focus.
    #[serde(default)]
    pub offer_clipboard_folder: bool,
    #[serde(default)]
    pub reopen_previous_tabs: bool,
    #[serde(default)]
    pub last_session_tabs: Vec<String>,
    pub col_widths_dip: [i32; 4],
    #[serde(default)]
    pub details_columns: Vec<String>,
    #[serde(default)]
    pub column_widths_dip: BTreeMap<String, i32>,
    pub default_sort: SortSpec,
    #[serde(default)]
    pub folder_sorts: BTreeMap<String, SortSpec>,
    pub everything_mode: EverythingMode,
    pub everything_custom_path: String,
    pub lightpad_mode: EverythingMode,
    pub lightpad_custom_path: String,
    pub lightframe_mode: EverythingMode,
    pub lightframe_custom_path: String,
    pub update_channel: UpdateChannel,
    #[serde(default = "default_true")]
    pub open_external_in_existing_window: bool,
    #[serde(default = "default_true")]
    pub search_use_everything_index: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: 1,
            placement: WindowPlacementSettings::default(),
            pins: Vec::new(),
            pins_seeded: false,
            first_run_pins: Vec::new(),
            nav_pane_visible: true,
            nav_pane_width_dip: 212,
            compact_rows: false,
            view_mode: FolderViewMode::Detailed,
            show_hidden: false,
            show_protected_system: false,
            confirm_recycle_delete: false,
            sync_tree_to_folder: false,
            offer_clipboard_folder: false,
            reopen_previous_tabs: false,
            last_session_tabs: Vec::new(),
            col_widths_dip: [320, 190, 175, 110],
            details_columns: Vec::new(),
            column_widths_dip: BTreeMap::new(),
            default_sort: SortSpec {
                column: SortColumn::Name,
                direction: SortDirection::Ascending,
            },
            folder_sorts: BTreeMap::new(),
            everything_mode: EverythingMode::Auto,
            everything_custom_path: String::new(),
            lightpad_mode: EverythingMode::Auto,
            lightpad_custom_path: String::new(),
            lightframe_mode: EverythingMode::Auto,
            lightframe_custom_path: String::new(),
            update_channel: UpdateChannel::Stable,
            open_external_in_existing_window: true,
            search_use_everything_index: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct DirtyFields {
    pub placement: bool,
    pub pins: bool,
    pub nav_pane_visible: bool,
    pub nav_pane_width_dip: bool,
    pub compact_rows: bool,
    pub view_mode: bool,
    pub show_hidden: bool,
    pub show_protected_system: bool,
    pub confirm_recycle_delete: bool,
    pub sync_tree_to_folder: bool,
    pub offer_clipboard_folder: bool,
    pub session_tabs: bool,
    pub col_widths_dip: bool,
    pub details_columns: bool,
    pub default_sort: bool,
    pub folder_sorts: bool,
    pub everything: bool,
    pub companions: bool,
    pub update_channel: bool,
    pub default_explorer: bool,
    pub search_use_everything_index: bool,
}

impl DirtyFields {
    pub fn any(&self) -> bool {
        self.placement
            || self.pins
            || self.nav_pane_visible
            || self.nav_pane_width_dip
            || self.compact_rows
            || self.view_mode
            || self.show_hidden
            || self.show_protected_system
            || self.confirm_recycle_delete
            || self.sync_tree_to_folder
            || self.offer_clipboard_folder
            || self.session_tabs
            || self.col_widths_dip
            || self.details_columns
            || self.default_sort
            || self.folder_sorts
            || self.everything
            || self.companions
            || self.update_channel
            || self.default_explorer
            || self.search_use_everything_index
    }

    fn add(&mut self, other: DirtyFields) {
        self.placement |= other.placement;
        self.pins |= other.pins;
        self.nav_pane_visible |= other.nav_pane_visible;
        self.nav_pane_width_dip |= other.nav_pane_width_dip;
        self.compact_rows |= other.compact_rows;
        self.view_mode |= other.view_mode;
        self.show_hidden |= other.show_hidden;
        self.show_protected_system |= other.show_protected_system;
        self.confirm_recycle_delete |= other.confirm_recycle_delete;
        self.sync_tree_to_folder |= other.sync_tree_to_folder;
        self.offer_clipboard_folder |= other.offer_clipboard_folder;
        self.session_tabs |= other.session_tabs;
        self.col_widths_dip |= other.col_widths_dip;
        self.details_columns |= other.details_columns;
        self.default_sort |= other.default_sort;
        self.folder_sorts |= other.folder_sorts;
        self.everything |= other.everything;
        self.companions |= other.companions;
        self.update_channel |= other.update_channel;
        self.default_explorer |= other.default_explorer;
        self.search_use_everything_index |= other.search_use_everything_index;
    }

    /// Drop bits that a successful save already wrote. Bits set after that snapshot stay dirty.
    pub fn clear_written(&mut self, written: DirtyFields) {
        if written.placement {
            self.placement = false;
        }
        if written.pins {
            self.pins = false;
        }
        if written.nav_pane_visible {
            self.nav_pane_visible = false;
        }
        if written.nav_pane_width_dip {
            self.nav_pane_width_dip = false;
        }
        if written.compact_rows {
            self.compact_rows = false;
        }
        if written.view_mode {
            self.view_mode = false;
        }
        if written.show_hidden {
            self.show_hidden = false;
        }
        if written.show_protected_system {
            self.show_protected_system = false;
        }
        if written.confirm_recycle_delete {
            self.confirm_recycle_delete = false;
        }
        if written.sync_tree_to_folder {
            self.sync_tree_to_folder = false;
        }
        if written.offer_clipboard_folder {
            self.offer_clipboard_folder = false;
        }
        if written.session_tabs {
            self.session_tabs = false;
        }
        if written.col_widths_dip {
            self.col_widths_dip = false;
        }
        if written.details_columns {
            self.details_columns = false;
        }
        if written.default_sort {
            self.default_sort = false;
        }
        if written.folder_sorts {
            self.folder_sorts = false;
        }
        if written.everything {
            self.everything = false;
        }
        if written.companions {
            self.companions = false;
        }
        if written.update_channel {
            self.update_channel = false;
        }
        if written.default_explorer {
            self.default_explorer = false;
        }
        if written.search_use_everything_index {
            self.search_use_everything_index = false;
        }
    }
}

pub struct LoadedSettings {
    pub settings: Settings,
    pub path: PathBuf,
    pub notice: Option<String>,
}

pub fn default_settings_path() -> Option<PathBuf> {
    unsafe {
        let Ok(pwstr) = SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, None) else {
            return None;
        };
        let wp = WidePath::from_slice(pwstr.as_wide());
        CoTaskMemFree(Some(pwstr.0 as *const _));
        Some(
            PathBuf::from(wp.to_os_string())
                .join("LightCommander")
                .join("settings.json"),
        )
    }
}

pub fn read_explorer_show_hidden() -> bool {
    let sub_w: Vec<u16> = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let val_w: Vec<u16> = "Hidden".encode_utf16().chain(Some(0)).collect();
    unsafe {
        let mut hkey = Default::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sub_w.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let mut data: u32 = 0;
        let mut size: u32 = std::mem::size_of::<u32>() as u32;
        let mut kind = REG_VALUE_TYPE(REG_DWORD.0);
        let res = RegGetValueW(
            hkey,
            None,
            PCWSTR(val_w.as_ptr()),
            RRF_RT_REG_DWORD,
            Some(&mut kind),
            Some(&mut data as *mut _ as *mut _),
            Some(&mut size),
        );
        let _ = RegCloseKey(hkey);
        res.is_ok() && data == 1
    }
}

pub fn load_settings(override_path: Option<PathBuf>) -> LoadedSettings {
    let is_default_store = override_path.is_none();
    let path = override_path
        .or_else(default_settings_path)
        .unwrap_or_else(|| PathBuf::from("settings.json"));

    let mut notice = None;
    let settings = match read_settings_file(&path) {
        DiskSettings::Content(raw) => {
            let parsed = parse_settings(&raw, &Settings::default());
            if parsed.damage != Damage::None {
                notice = Some(
                    match (backup_damaged_file(&path, &raw), parsed.damage) {
                        (Err(_), _) => {
                            "Settings file was damaged and could not be backed up; it is left unchanged."
                        }
                        (Ok(()), Damage::Some) => {
                            "Some settings were damaged and were reset; preserved a backup of the file."
                        }
                        (Ok(()), _) => {
                            "Settings file was malformed; preserved a backup and loaded defaults."
                        }
                    }
                    .to_string(),
                );
            }
            let mut s = parsed.settings;
            s.nav_pane_width_dip = s.nav_pane_width_dip.clamp(140, 480);
            s
        }
        DiskSettings::Missing => {
            let mut s = Settings::default();
            if is_default_store {
                s.show_hidden = read_explorer_show_hidden();
            }
            s
        }
        other => {
            notice = Some(
                match other {
                    DiskSettings::TooLarge => {
                        "Settings file exceeded size limit; using session defaults."
                    }
                    _ => "Could not read settings; using session defaults.",
                }
                .to_string(),
            );
            Settings {
                // The user's pins exist but are unknown, so do not add the first-run pins to them.
                pins_seeded: true,
                ..Settings::default()
            }
        }
    };

    LoadedSettings {
        settings,
        path,
        notice,
    }
}

enum DiskSettings {
    Missing,
    TooLarge,
    /// The file is there but locked or not readable. That says nothing about its contents.
    Unreadable(String),
    Content(Vec<u8>),
}

fn read_settings_file(path: &Path) -> DiskSettings {
    let mut attempt = 0;
    loop {
        let mut raw = Vec::new();
        let read =
            fs::File::open(path).and_then(|f| f.take(MAX_SETTINGS_BYTES + 1).read_to_end(&mut raw));
        match read {
            Ok(_) if raw.len() as u64 > MAX_SETTINGS_BYTES => return DiskSettings::TooLarge,
            Ok(_) => return DiskSettings::Content(raw),
            Err(e) if e.kind() == ErrorKind::NotFound => return DiskSettings::Missing,
            Err(e) if attempt == 4 => return DiskSettings::Unreadable(e.to_string()),
            // Virus scanners and backup tools hold the file only for a moment.
            Err(_) => std::thread::sleep(Duration::from_millis(30)),
        }
        attempt += 1;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Damage {
    None,
    /// Some values were unusable, the others were read.
    Some,
    /// Nothing could be read.
    All,
}

struct ParsedSettings {
    settings: Settings,
    damage: Damage,
}

/// Read each field by itself. Fields that are missing or unusable come from `fallback`.
fn parse_settings(raw: &[u8], fallback: &Settings) -> ParsedSettings {
    let raw = raw.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(raw);
    let text = String::from_utf8_lossy(raw);
    let mut damage = if std::str::from_utf8(raw).is_ok() {
        Damage::None
    } else {
        Damage::Some
    };
    let Ok(Value::Object(fields)) = serde_json::from_str::<Value>(&text) else {
        return ParsedSettings {
            settings: fallback.clone(),
            damage: Damage::All,
        };
    };
    let mut merged = match serde_json::to_value(fallback) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    };
    for (name, value) in fields {
        let accepts = |v: Value| {
            let one = Map::from_iter([(name.clone(), v)]);
            serde_json::from_value::<Settings>(Value::Object(one)).is_ok()
        };
        if accepts(value.clone()) {
            merged.insert(name, value);
        } else {
            damage = Damage::Some;
            if let Some(rest) = salvage(value, &accepts) {
                merged.insert(name, rest);
            }
        }
    }
    let mut settings: Settings =
        serde_json::from_value(Value::Object(merged)).unwrap_or_else(|_| fallback.clone());
    if damage != Damage::None {
        settings.pins.retain(|pin| !pin.path.is_empty());
        for pin in &mut settings.pins {
            if pin.label.is_empty() {
                pin.label = WidePath::from_str_lossless(&pin.path).display_name();
            }
        }
    }
    ParsedSettings { settings, damage }
}

/// Drop the unusable parts of a list or an object and keep the rest.
fn salvage(value: Value, accepts: &dyn Fn(Value) -> bool) -> Option<Value> {
    if accepts(value.clone()) {
        return Some(value);
    }
    let rest = match value {
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .filter_map(|item| salvage(item, &|v| accepts(Value::Array(vec![v]))))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .filter_map(|(key, item)| {
                    let kept = salvage(item, &|v| {
                        accepts(Value::Object(Map::from_iter([(key.clone(), v)])))
                    })?;
                    Some((key, kept))
                })
                .collect(),
        ),
        _ => return None,
    };
    accepts(rest.clone()).then_some(rest)
}

/// `<settings file>.corrupt-YYYYMMDD-HHMMSS-mmm` (UTC)
fn is_backup_name(name: &str, settings_name: &str) -> bool {
    const PATTERN: &[u8] = b".corrupt-00000000-000000-000";
    name.strip_prefix(settings_name).is_some_and(|rest| {
        rest.len() == PATTERN.len()
            && rest.bytes().zip(PATTERN).all(|(c, p)| match p {
                b'0' => c.is_ascii_digit(),
                _ => c == *p,
            })
    })
}

/// The dated backups this module made for `path`, oldest first.
fn dated_backups(path: &Path) -> Vec<PathBuf> {
    let (Some(dir), Some(settings_name)) = (path.parent(), path.file_name()) else {
        return Vec::new();
    };
    let settings_name = settings_name.to_string_lossy();
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let mut found: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            entry.file_type().is_ok_and(|t| t.is_file())
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| is_backup_name(name, &settings_name))
        })
        .map(|entry| entry.path())
        .collect();
    found.sort();
    found
}

/// Keep the damaged contents `raw` in a dated file next to `path`. Contents that already have a
/// backup are not stored again, so repeated starts do not push older backups out.
fn backup_damaged_file(path: &Path, raw: &[u8]) -> Result<(), String> {
    let existing = dated_backups(path);
    if existing
        .iter()
        .any(|old| fs::read(old).is_ok_and(|content| content == raw))
    {
        return Ok(());
    }
    let settings_name = path.file_name().unwrap_or_default().to_string_lossy();
    let now = unsafe { GetSystemTime() };
    for step in 0..1000 {
        let backup = path.with_file_name(format!(
            "{settings_name}.corrupt-{:04}{:02}{:02}-{:02}{:02}{:02}-{:03}",
            now.wYear,
            now.wMonth,
            now.wDay,
            now.wHour,
            now.wMinute,
            now.wSecond,
            (now.wMilliseconds + step) % 1000
        ));
        let mut file = match fs::File::create_new(&backup) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Back up damaged settings: {e}")),
        };
        if let Err(e) = file.write_all(raw).and_then(|()| file.sync_all()) {
            drop(file);
            let _ = fs::remove_file(&backup);
            return Err(format!("Back up damaged settings: {e}"));
        }
        // `existing` does not hold the new backup, so a clock that went back cannot remove it.
        let excess = (existing.len() + 1).saturating_sub(MAX_BACKUPS);
        for old in &existing[..excess] {
            let _ = fs::remove_file(old);
        }
        return Ok(());
    }
    Err("Back up damaged settings: no free file name".to_string())
}

struct NamedMutexGuard(HANDLE);
impl Drop for NamedMutexGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = ReleaseMutex(self.0);
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn acquire_settings_mutex() -> Option<NamedMutexGuard> {
    let name_w: Vec<u16> = SETTINGS_MUTEX_NAME.encode_utf16().collect();
    unsafe {
        let Ok(h) = CreateMutexW(None, false, PCWSTR(name_w.as_ptr())) else {
            return None;
        };
        let wait = WaitForSingleObject(h, 2_000);
        if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
            Some(NamedMutexGuard(h))
        } else {
            let _ = CloseHandle(h);
            None
        }
    }
}

/// The entries whose value differs between `loaded` and `wanted` are changed in `disk`.
fn merge_map<V: Clone + PartialEq>(
    disk: &mut BTreeMap<String, V>,
    loaded: &BTreeMap<String, V>,
    wanted: &BTreeMap<String, V>,
) {
    disk.retain(|key, _| wanted.contains_key(key) || !loaded.contains_key(key));
    for (key, value) in wanted {
        if loaded.get(key) != Some(value) {
            disk.insert(key.clone(), value.clone());
        }
    }
}

fn pin_key(pin: &PinEntry) -> String {
    crate::shell::jumplist::normalize_jump_path(&pin.path).to_ascii_lowercase()
}

/// Repeat on `disk` what changed between `loaded` and `wanted`: removals, additions, new labels
/// and a new order. Pins that only another window added or removed stay as they are on disk.
fn merge_pins(disk: &mut Vec<PinEntry>, loaded: &[PinEntry], wanted: &[PinEntry]) {
    if disk == loaded {
        *disk = wanted.to_vec();
        return;
    }
    let find = |pins: &[PinEntry], key: &str| pins.iter().position(|p| pin_key(p) == key);
    disk.retain(|pin| {
        let key = pin_key(pin);
        find(wanted, &key).is_some() || find(loaded, &key).is_none()
    });

    // The pins both lists know trade places among themselves; the others do not move.
    let order = |of: &[PinEntry], within: &[PinEntry]| -> Vec<String> {
        of.iter()
            .map(pin_key)
            .filter(|key| find(within, key).is_some())
            .collect()
    };
    if order(loaded, wanted) != order(wanted, loaded) {
        let slots: Vec<usize> = (0..disk.len())
            .filter(|&i| find(wanted, &pin_key(&disk[i])).is_some())
            .collect();
        let mut sorted: Vec<PinEntry> = slots.iter().map(|&i| disk[i].clone()).collect();
        sorted.sort_by_key(|pin| find(wanted, &pin_key(pin)));
        for (slot, pin) in slots.into_iter().zip(sorted) {
            disk[slot] = pin;
        }
    }

    for (i, pin) in wanted.iter().enumerate() {
        let key = pin_key(pin);
        let known = find(loaded, &key);
        if let Some(at) = find(disk, &key) {
            if known.is_none_or(|k| loaded[k] != *pin) {
                disk[at] = pin.clone();
            }
        } else if known.is_none() {
            let before = wanted[..i].iter().rev();
            let at = before
                .filter_map(|p| find(disk, &pin_key(p)))
                .next()
                .map(|at| at + 1)
                .or_else(|| {
                    let mut after = wanted[i + 1..].iter();
                    after.find_map(|p| find(disk, &pin_key(p)))
                })
                .unwrap_or(disk.len());
            disk.insert(at, pin.clone());
        }
    }
}

/// Merge only touched fields under a per-user named mutex and replace atomically.
///
/// `loaded` is what this window read or last saved. Lists are merged by applying the difference
/// between `loaded` and `local` to the file, so changes made by other windows survive.
pub fn save_settings_merged(
    path: &Path,
    loaded: &Settings,
    local: &Settings,
    dirty: DirtyFields,
) -> Result<(), String> {
    if !dirty.any() {
        return Ok(());
    }
    let _lock = acquire_settings_mutex().ok_or_else(|| {
        "Another LightCommander window is saving settings. Try again.".to_string()
    })?;

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("Create settings dir: {e}"))?;
    }

    // Re-read the file before merging so concurrent windows don't clobber each other. A file that is
    // too large or cannot be read is left untouched. What the file does not hold, because it is
    // missing or damaged, comes from this window.
    let mut base = match read_settings_file(path) {
        DiskSettings::Content(raw) => {
            // Whether the file has its first-run pins must come from the file.
            let fallback = Settings {
                pins_seeded: loaded.pins_seeded,
                ..local.clone()
            };
            let parsed = parse_settings(&raw, &fallback);
            if parsed.damage != Damage::None {
                backup_damaged_file(path, &raw)?;
            }
            parsed.settings
        }
        DiskSettings::Missing => local.clone(),
        DiskSettings::TooLarge => {
            return Err(
                "Settings file exceeded the size limit; left the file unchanged.".to_string(),
            );
        }
        DiskSettings::Unreadable(e) => return Err(format!("Cannot read settings for merge: {e}")),
    };

    base.version = 1;
    if dirty.placement {
        base.placement = local.placement.clone();
    }
    if dirty.pins {
        let mut known = loaded.pins.clone();
        if base.pins_seeded && !loaded.pins_seeded {
            // The user already has a pin list, so this window's first-run pins are no additions.
            known.extend_from_slice(&local.first_run_pins);
        }
        merge_pins(&mut base.pins, &known, &local.pins);
        base.pins_seeded |= local.pins_seeded;
    }
    if dirty.nav_pane_visible {
        base.nav_pane_visible = local.nav_pane_visible;
    }
    if dirty.nav_pane_width_dip {
        base.nav_pane_width_dip = local.nav_pane_width_dip;
    }
    if dirty.compact_rows {
        base.compact_rows = local.compact_rows;
    }
    if dirty.view_mode {
        base.view_mode = local.view_mode;
    }
    if dirty.show_hidden {
        base.show_hidden = local.show_hidden;
    }
    if dirty.show_protected_system {
        base.show_protected_system = local.show_protected_system;
    }
    if dirty.confirm_recycle_delete {
        base.confirm_recycle_delete = local.confirm_recycle_delete;
    }
    if dirty.sync_tree_to_folder {
        base.sync_tree_to_folder = local.sync_tree_to_folder;
    }
    if dirty.offer_clipboard_folder {
        base.offer_clipboard_folder = local.offer_clipboard_folder;
    }
    if dirty.session_tabs {
        // Every closing window hands in its tabs. That must not undo a switch in another window.
        if local.reopen_previous_tabs != loaded.reopen_previous_tabs {
            base.reopen_previous_tabs = local.reopen_previous_tabs;
        }
        if base.reopen_previous_tabs && local.reopen_previous_tabs {
            base.last_session_tabs = local.last_session_tabs.clone();
        } else if !base.reopen_previous_tabs {
            base.last_session_tabs.clear();
        }
    }
    if dirty.col_widths_dip {
        for (i, width) in local.col_widths_dip.into_iter().enumerate() {
            if width != loaded.col_widths_dip[i] {
                base.col_widths_dip[i] = width;
            }
        }
        merge_map(
            &mut base.column_widths_dip,
            &loaded.column_widths_dip,
            &local.column_widths_dip,
        );
    }
    if dirty.details_columns {
        base.details_columns = local.details_columns.clone();
    }
    if dirty.default_sort {
        base.default_sort = local.default_sort;
    }
    if dirty.folder_sorts {
        merge_map(
            &mut base.folder_sorts,
            &loaded.folder_sorts,
            &local.folder_sorts,
        );
        while base.folder_sorts.len() > MAX_FOLDER_SORTS {
            // Prefer to forget a folder that this save did not touch.
            let untouched =
                |key: &&String| loaded.folder_sorts.get(*key) == local.folder_sorts.get(*key);
            let mut keys = base.folder_sorts.keys();
            let victim = keys.clone().find(untouched).or_else(|| keys.next());
            let Some(victim) = victim.cloned() else { break };
            base.folder_sorts.remove(&victim);
        }
    }
    if dirty.everything {
        base.everything_mode = local.everything_mode;
        base.everything_custom_path = local.everything_custom_path.clone();
    }
    if dirty.companions {
        // One bit stands for two apps, so only the one that changed here may be written.
        if (local.lightpad_mode, &local.lightpad_custom_path)
            != (loaded.lightpad_mode, &loaded.lightpad_custom_path)
        {
            base.lightpad_mode = local.lightpad_mode;
            base.lightpad_custom_path = local.lightpad_custom_path.clone();
        }
        if (local.lightframe_mode, &local.lightframe_custom_path)
            != (loaded.lightframe_mode, &loaded.lightframe_custom_path)
        {
            base.lightframe_mode = local.lightframe_mode;
            base.lightframe_custom_path = local.lightframe_custom_path.clone();
        }
    }
    if dirty.update_channel {
        base.update_channel = local.update_channel;
    }
    if dirty.default_explorer {
        base.open_external_in_existing_window = local.open_external_in_existing_window;
    }
    if dirty.search_use_everything_index {
        base.search_use_everything_index = local.search_use_everything_index;
    }

    let json = serde_json::to_string_pretty(&base).map_err(|e| e.to_string())?;
    if json.len() as u64 > MAX_SETTINGS_BYTES {
        return Err("Settings would exceed the size limit; left the file unchanged.".to_string());
    }
    let tmp_path = path.with_file_name(format!("settings.json.tmp.{}", std::process::id()));
    let written = fs::File::create(&tmp_path).and_then(|mut f| {
        f.write_all(json.as_bytes())?;
        f.sync_all()
    });
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Write temp settings: {e}"));
    }

    let tmp_w: Vec<u16> = WidePath::from_os_str(tmp_path.as_os_str()).to_wide_z();
    let dst_w: Vec<u16> = WidePath::from_os_str(path.as_os_str()).to_wide_z();
    let res = unsafe {
        MoveFileExW(
            PCWSTR(tmp_w.as_ptr()),
            PCWSTR(dst_w.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Atomic replace settings failed: {e}"));
    }
    Ok(())
}

#[derive(Default)]
struct SaverState {
    /// The newest settings handed over, and which of their fields are not on disk yet.
    latest: Settings,
    unsaved: DirtyFields,
    /// Fields handed over again while a write was running.
    during_write: DirtyFields,
    writing: bool,
    due: Option<Instant>,
    first_change: Option<Instant>,
    /// Failed attempts since the last successful one.
    failures: u32,
    error: Option<String>,
    /// The error was reported and nothing was handed over since.
    reported: bool,
    flushing: bool,
    closed: bool,
}

impl SaverState {
    fn is_saved(&self) -> bool {
        !self.writing && !self.unsaved.any()
    }
}

#[derive(Default)]
struct SaverShared {
    state: Mutex<SaverState>,
    changed: Condvar,
}

impl SaverShared {
    /// The lock is only held to copy state, never during disk access.
    fn lock(&self) -> MutexGuard<'_, SaverState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait<'a>(
        &self,
        state: MutexGuard<'a, SaverState>,
        timeout: Duration,
    ) -> MutexGuard<'a, SaverState> {
        match self.changed.wait_timeout(state, timeout) {
            Ok((state, _)) => state,
            Err(e) => e.into_inner().0,
        }
    }
}

/// Saves settings on a background thread. It owns the unsaved fields it was given until they are
/// on disk: a failed save is repeated, and `flush` waits for the rest before the app exits.
pub struct SettingsSaver {
    shared: Arc<SaverShared>,
}

impl SettingsSaver {
    /// `loaded` is what the window read from `path`. `on_error` runs on the saver thread when
    /// saving keeps failing, and again only after further changes. `last_error` has the text.
    pub fn start(
        path: PathBuf,
        loaded: Settings,
        on_error: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        Self::start_with(
            loaded,
            on_error,
            move |loaded: &Settings, local: &Settings, dirty| {
                save_settings_merged(&path, loaded, local, dirty)
            },
        )
    }

    fn start_with(
        loaded: Settings,
        on_error: impl Fn() + Send + 'static,
        save: impl Fn(&Settings, &Settings, DirtyFields) -> Result<(), String> + Send + 'static,
    ) -> Result<Self, String> {
        let shared = Arc::new(SaverShared::default());
        let worker = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("lc-settings".into())
            .spawn(move || run_saver(&worker, loaded, on_error, save))
            .map_err(|e| format!("Start settings thread: {e}"))?;
        Ok(Self { shared })
    }

    /// Hand over changed fields. Never waits for the disk. `now` skips the debounce.
    pub fn submit(&self, settings: Settings, dirty: DirtyFields, now: bool) {
        if !dirty.any() {
            return;
        }
        let mut state = self.shared.lock();
        state.latest = settings;
        state.unsaved.add(dirty);
        state.reported = false;
        if state.writing {
            state.during_write.add(dirty);
        }
        let at = Instant::now();
        let first = *state.first_change.get_or_insert(at);
        state.due = Some(if now {
            at
        } else {
            (at + SAVE_DEBOUNCE).min(first + SAVE_MAX_DELAY)
        });
        self.shared.changed.notify_all();
    }

    /// Wait until everything handed over is on disk, at most for `timeout`.
    pub fn flush(&self, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        let mut state = self.shared.lock();
        if state.is_saved() {
            return Ok(());
        }
        state.flushing = true;
        state.failures = 0;
        state.due = Some(Instant::now());
        self.shared.changed.notify_all();
        let result = loop {
            if state.is_saved() {
                break Ok(());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || (state.failures >= FLUSH_ATTEMPTS && !state.writing) {
                break Err(state
                    .error
                    .clone()
                    .unwrap_or_else(|| "Saving settings took too long.".to_string()));
            }
            state = self.shared.wait(state, left);
        };
        state.flushing = false;
        result
    }

    /// Why saving fails, until it works again.
    pub fn last_error(&self) -> Option<String> {
        self.shared.lock().error.clone()
    }
}

/// Status text for a save error. It comes first, because long status text is cut off at the end.
pub fn notice_with_error(current: Option<String>, error: &str) -> String {
    match current {
        Some(notice) if notice.contains(error) => notice,
        Some(notice) => format!("{error} {notice}"),
        None => error.to_string(),
    }
}

impl Drop for SettingsSaver {
    fn drop(&mut self) {
        {
            let mut state = self.shared.lock();
            state.closed = true;
            state.due = Some(Instant::now());
        }
        self.shared.changed.notify_all();
    }
}

fn run_saver(
    shared: &SaverShared,
    mut loaded: Settings,
    on_error: impl Fn(),
    save: impl Fn(&Settings, &Settings, DirtyFields) -> Result<(), String>,
) {
    let mut state = shared.lock();
    loop {
        if state.closed && (!state.unsaved.any() || state.failures >= FLUSH_ATTEMPTS) {
            return;
        }
        let wait = match state.due {
            Some(due) if state.unsaved.any() => due.saturating_duration_since(Instant::now()),
            _ => Duration::MAX,
        };
        if !wait.is_zero() {
            state = shared.wait(state, wait);
            continue;
        }
        let local = state.latest.clone();
        let dirty = state.unsaved;
        state.writing = true;
        state.during_write = DirtyFields::default();
        state.first_change = None;
        drop(state);

        let result = catch_unwind(AssertUnwindSafe(|| save(&loaded, &local, dirty)))
            .unwrap_or_else(|_| Err("Saving settings failed unexpectedly.".to_string()));

        state = shared.lock();
        state.writing = false;
        let mut report = false;
        match result {
            Ok(()) => {
                let again = state.during_write;
                state.unsaved.clear_written(dirty);
                state.unsaved.add(again);
                state.failures = 0;
                state.error = None;
                if dirty.pins {
                    loaded.pins = local.pins;
                    loaded.pins_seeded = local.pins_seeded;
                }
                if dirty.folder_sorts {
                    loaded.folder_sorts = local.folder_sorts;
                }
                if dirty.session_tabs {
                    loaded.reopen_previous_tabs = local.reopen_previous_tabs;
                }
                if dirty.companions {
                    loaded.lightpad_mode = local.lightpad_mode;
                    loaded.lightpad_custom_path = local.lightpad_custom_path;
                    loaded.lightframe_mode = local.lightframe_mode;
                    loaded.lightframe_custom_path = local.lightframe_custom_path;
                }
                if dirty.col_widths_dip {
                    loaded.col_widths_dip = local.col_widths_dip;
                    loaded.column_widths_dip = local.column_widths_dip;
                }
            }
            Err(e) => {
                state.failures = state.failures.saturating_add(1);
                state.error = Some(e);
                let pause = if state.flushing || state.closed {
                    FLUSH_RETRY
                } else {
                    // The first retry is quiet: most failures are another program's short lock.
                    report = state.failures >= 2 && !state.reported;
                    state.reported |= report;
                    if state.failures == 1 {
                        SAVE_RETRY_FIRST
                    } else {
                        SAVE_RETRY
                    }
                };
                state.due = Some(Instant::now() + pause);
            }
        }
        shared.changed.notify_all();
        if report {
            drop(state);
            on_error();
            state = shared.lock();
        }
    }
}

impl Settings {
    pub fn effective_details_columns(&self) -> Vec<String> {
        crate::shell::columns::normalize_details_columns(&self.details_columns)
    }
}

pub fn folder_sort_key(path: &WidePath) -> String {
    path.to_string_lossy().to_lowercase()
}

pub fn get_folder_sort(settings: &Settings, path: &WidePath) -> Option<SortSpec> {
    settings.folder_sorts.get(&folder_sort_key(path)).copied()
}

pub fn set_folder_sort(settings: &mut Settings, path: &WidePath, sort: SortSpec) {
    let key = folder_sort_key(path);
    if !settings.folder_sorts.contains_key(&key)
        && settings.folder_sorts.len() >= MAX_FOLDER_SORTS
        && let Some(victim) = settings.folder_sorts.keys().next().cloned()
    {
        settings.folder_sorts.remove(&victim);
    }
    settings.folder_sorts.insert(key.clone(), sort);
    while settings.folder_sorts.len() > MAX_FOLDER_SORTS {
        if let Some(victim) = settings.folder_sorts.keys().find(|k| *k != &key).cloned() {
            settings.folder_sorts.remove(&victim);
        } else {
            break;
        }
    }
}

pub fn clear_folder_sort(settings: &mut Settings, path: &WidePath) -> bool {
    settings
        .folder_sorts
        .remove(&folder_sort_key(path))
        .is_some()
}

/// Center a dialog of exact `(width, height)` over `owner` (or the target monitor work area
/// if `owner` is invalid or minimized) and clamp its position inside that monitor's work area
/// without inflating smaller dialogs to main-window minimums.
pub fn center_and_clamp_dialog(owner: HWND, width: i32, height: i32) -> RECT {
    let w = width.max(1);
    let h = height.max(1);
    let owner_usable = !owner.0.is_null()
        && unsafe { IsWindow(Some(owner)).as_bool() && !IsIconic(owner).as_bool() };

    let mut owner_rect = RECT::default();
    let have_owner_rect = owner_usable && unsafe { GetWindowRect(owner, &mut owner_rect).is_ok() };

    let work = unsafe {
        let mon = if have_owner_rect {
            MonitorFromRect(&owner_rect, MONITOR_DEFAULTTONEAREST)
        } else if !owner.0.is_null() && IsWindow(Some(owner)).as_bool() {
            MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST)
        } else {
            MonitorFromWindow(HWND::default(), MONITOR_DEFAULTTOPRIMARY)
        };
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }
        }
    };

    center_and_clamp_dialog_in_work_area(have_owner_rect.then_some(owner_rect), work, w, h)
}

pub fn center_and_clamp_dialog_in_work_area(
    owner_rect: Option<RECT>,
    work: RECT,
    width: i32,
    height: i32,
) -> RECT {
    let work_w = (work.right - work.left).max(1);
    let work_h = (work.bottom - work.top).max(1);
    let clamped_w = width.max(1).min(work_w);
    let clamped_h = height.max(1).min(work_h);

    let (raw_x, raw_y) = if let Some(orc) = owner_rect {
        let cx = orc.left + ((orc.right - orc.left) - clamped_w) / 2;
        let cy = orc.top + ((orc.bottom - orc.top) - clamped_h) / 2;
        (cx, cy)
    } else {
        let cx = work.left + (work_w - clamped_w) / 2;
        let cy = work.top + (work_h - clamped_h) / 2;
        (cx, cy)
    };

    let x = raw_x.clamp(work.left, work.right - clamped_w);
    let y = raw_y.clamp(work.top, work.bottom - clamped_h);
    RECT {
        left: x,
        top: y,
        right: x + clamped_w,
        bottom: y + clamped_h,
    }
}

/// Clamp restored main window bounds to the nearest monitor work area.
pub fn clamp_rect_to_monitor(x: i32, y: i32, w: i32, h: i32) -> (i32, i32, i32, i32) {
    let min_w = 480;
    let min_h = 306;
    let w = w.max(min_w);
    let h = h.max(min_h);
    let rc = RECT {
        left: x,
        top: y,
        right: x.saturating_add(w),
        bottom: y.saturating_add(h),
    };
    unsafe {
        let mon = MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            let work = mi.rcWork;
            let actual_work_w = (work.right - work.left).max(1);
            let actual_work_h = (work.bottom - work.top).max(1);
            let clamped_w = w.min(actual_work_w.max(min_w)).min(actual_work_w);
            let clamped_h = h.min(actual_work_h.max(min_h)).min(actual_work_h);
            let max_x = (work.right - clamped_w).max(work.left);
            let max_y = (work.bottom - clamped_h).max(work.top);
            let clamped_x = x.clamp(work.left, max_x);
            let clamped_y = y.clamp(work.top, max_y);
            return (clamped_x, clamped_y, clamped_w, clamped_h);
        }
    }
    (x, y, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrupt_and_newer_settings_recover_safely() {
        let dir = std::env::temp_dir().join(format!("lc-set-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");

        // 1. Corrupt settings: loads defaults and preserves a dated backup
        fs::write(&p, "{ broken json !!!").unwrap();
        let loaded = load_settings(Some(p.clone()));
        assert!(loaded.notice.is_some());
        assert_eq!(loaded.settings.version, 1);
        assert_eq!(backup_contents(&p), [b"{ broken json !!!"]);

        // 2. Newer schema with unknown fields: parses cleanly, keeps known fields
        fs::write(
            &p,
            r#"{"version":99,"future_flag":true,"nav_pane_width_dip":260,"show_hidden":true}"#,
        )
        .unwrap();
        let loaded2 = load_settings(Some(p.clone()));
        assert!(loaded2.notice.is_none());
        assert_eq!(loaded2.settings.nav_pane_width_dip, 260);
        assert!(loaded2.settings.show_hidden);
        assert!(loaded2.settings.open_external_in_existing_window);
        assert!(loaded2.settings.search_use_everything_index);

        // 3. Concurrent field-level merge preserves untouched fields on disk
        let local_a = Settings {
            compact_rows: true,
            update_channel: UpdateChannel::Preview,
            lightpad_mode: EverythingMode::Custom,
            lightpad_custom_path: r"C:\apps\Lightpad\Lightpad.exe".to_string(),
            open_external_in_existing_window: false,
            search_use_everything_index: false,
            ..Default::default()
        };
        save_settings_merged(
            &p,
            &Settings::default(),
            &local_a,
            DirtyFields {
                compact_rows: true,
                update_channel: true,
                companions: true,
                default_explorer: true,
                search_use_everything_index: true,
                ..Default::default()
            },
        )
        .unwrap();
        let after = load_settings(Some(p.clone()));
        assert!(after.settings.compact_rows);
        assert!(after.settings.show_hidden);
        assert_eq!(after.settings.nav_pane_width_dip, 260);
        assert_eq!(after.settings.update_channel, UpdateChannel::Preview);
        assert_eq!(after.settings.lightpad_mode, EverythingMode::Custom);
        assert_eq!(
            after.settings.lightpad_custom_path,
            r"C:\apps\Lightpad\Lightpad.exe"
        );
        assert!(!after.settings.open_external_in_existing_window);
        assert!(!after.settings.search_use_everything_index);
        assert_eq!(after.settings.view_mode, FolderViewMode::Detailed);

        let local_view = Settings {
            view_mode: FolderViewMode::Thumbnails,
            ..Default::default()
        };
        save_settings_merged(
            &p,
            &Settings::default(),
            &local_view,
            DirtyFields {
                view_mode: true,
                ..Default::default()
            },
        )
        .unwrap();
        let after_view = load_settings(Some(p.clone()));
        assert_eq!(after_view.settings.view_mode, FolderViewMode::Thumbnails);
        assert!(after_view.settings.compact_rows);
        assert!(after_view.settings.show_hidden);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_sorts_key_normalization_cap_and_merge() {
        let mut settings = Settings::default();
        let downloads = WidePath::from_str_lossless(r"C:\Users\Alex\Downloads\");
        let downloads_alt_case = WidePath::from_str_lossless(r"c:/users/alex/downloads");
        assert_eq!(
            folder_sort_key(&downloads),
            folder_sort_key(&downloads_alt_case)
        );

        let newest_first = SortSpec {
            column: SortColumn::DateModified,
            direction: SortDirection::Descending,
        };
        set_folder_sort(&mut settings, &downloads, newest_first);
        assert_eq!(
            get_folder_sort(&settings, &downloads_alt_case),
            Some(newest_first)
        );

        // Cap at 64 entries
        for i in 0..80 {
            let p = WidePath::from_str_lossless(&format!(r"C:\Folders\Dir_{i:03}"));
            set_folder_sort(
                &mut settings,
                &p,
                SortSpec {
                    column: SortColumn::Size,
                    direction: SortDirection::Descending,
                },
            );
        }
        assert_eq!(settings.folder_sorts.len(), MAX_FOLDER_SORTS);
        let newest_path = WidePath::from_str_lossless(r"C:\Folders\Dir_079");
        assert!(get_folder_sort(&settings, &newest_path).is_some());
        assert!(clear_folder_sort(&mut settings, &newest_path));
        assert!(get_folder_sort(&settings, &newest_path).is_none());

        // Merge persistence
        let dir = std::env::temp_dir().join(format!(
            "lc-fsort-test-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");

        save_settings_merged(
            &p,
            &Settings::default(),
            &settings,
            DirtyFields {
                folder_sorts: true,
                ..Default::default()
            },
        )
        .unwrap();
        let reloaded = load_settings(Some(p));
        assert_eq!(reloaded.settings.folder_sorts, settings.folder_sorts);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_settings_file_is_left_unchanged() {
        let dir = std::env::temp_dir().join(format!(
            "lc-set-big-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        let mut big = vec![b'x'; (MAX_SETTINGS_BYTES as usize) + 64];
        big[0] = b'{';
        fs::write(&p, &big).unwrap();
        let err = save_settings_merged(
            &p,
            &Settings::default(),
            &Settings {
                pins: vec![PinEntry {
                    label: "Desktop".to_string(),
                    path: r"C:\Users\Desktop".to_string(),
                }],
                ..Settings::default()
            },
            DirtyFields {
                pins: true,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(err.contains("size limit"));
        assert_eq!(fs::read(&p).unwrap(), big);
        assert!(backup_contents(&p).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn placement_save_keeps_pins_written_by_another_window() {
        let dir = std::env::temp_dir().join(format!(
            "lc-set-pins-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");
        let with_pin = Settings {
            pins: vec![PinEntry {
                label: "Photos".to_string(),
                path: r"D:\Photos".to_string(),
            }],
            pins_seeded: true,
            ..Settings::default()
        };
        save_settings_merged(
            &p,
            &Settings::default(),
            &with_pin,
            DirtyFields {
                pins: true,
                ..Default::default()
            },
        )
        .unwrap();

        let mut dirty = DirtyFields {
            pins: true,
            placement: true,
            ..Default::default()
        };
        dirty.clear_written(DirtyFields {
            pins: true,
            ..Default::default()
        });
        assert!(!dirty.pins);
        assert!(dirty.placement);

        let other_window = Settings {
            placement: WindowPlacementSettings {
                x: 12,
                y: 24,
                width: 800,
                height: 600,
                maximized: false,
            },
            pins: Vec::new(),
            ..Settings::default()
        };
        save_settings_merged(&p, &Settings::default(), &other_window, dirty).unwrap();
        let loaded = load_settings(Some(p));
        assert_eq!(loaded.settings.pins, with_pin.pins);
        assert_eq!(loaded.settings.placement.x, 12);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn center_and_clamp_dialog_preserves_small_dimensions_and_centers_on_owner() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let owner = RECT {
            left: 100,
            top: 80,
            right: 1100,
            bottom: 680,
        };
        // Dialog smaller than 480x306 must NOT be inflated.
        let rc = center_and_clamp_dialog_in_work_area(Some(owner), work, 470, 225);
        assert_eq!(rc.right - rc.left, 470);
        assert_eq!(rc.bottom - rc.top, 225);
        assert_eq!(rc.left, 100 + (1000 - 470) / 2);
        assert_eq!(rc.top, 80 + (600 - 225) / 2);

        // Off-screen owner clamps dialog inside work area.
        let off_owner = RECT {
            left: 1700,
            top: 900,
            right: 2200,
            bottom: 1200,
        };
        let clamped = center_and_clamp_dialog_in_work_area(Some(off_owner), work, 400, 200);
        assert_eq!(clamped.right, 1920);
        assert_eq!(clamped.bottom, 1040);

        // Missing/minimized owner falls back to work-area center.
        let centered = center_and_clamp_dialog_in_work_area(None, work, 400, 200);
        assert_eq!(centered.left, (1920 - 400) / 2);
        assert_eq!(centered.top, (1040 - 200) / 2);
    }

    #[test]
    fn new_settings_fields_default_cleanly_on_legacy_json() {
        let parsed: Settings =
            serde_json::from_str(r#"{"version":1,"show_hidden":true}"#).expect("parse");
        assert!(parsed.show_hidden);
        assert!(!parsed.show_protected_system);
        assert!(!parsed.confirm_recycle_delete);
        assert!(!parsed.sync_tree_to_folder);
        assert!(!parsed.offer_clipboard_folder);
        assert!(!parsed.reopen_previous_tabs);
        assert!(parsed.last_session_tabs.is_empty());
    }

    /// What a window does when it saves: `loaded` is what it read, `wanted` what it shows now.
    fn save_from(p: &Path, loaded: &Settings, wanted: &Settings, dirty: DirtyFields) {
        try_save_from(p, loaded, wanted, dirty).unwrap();
    }

    fn try_save_from(
        p: &Path,
        loaded: &Settings,
        wanted: &Settings,
        dirty: DirtyFields,
    ) -> Result<(), String> {
        save_settings_merged(p, loaded, wanted, dirty)
    }

    fn test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lc-set-{tag}-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn pin(path: &str) -> PinEntry {
        PinEntry {
            label: path.rsplit('\\').next().unwrap().to_string(),
            path: path.to_string(),
        }
    }

    fn pin_paths(settings: &Settings) -> Vec<&str> {
        settings.pins.iter().map(|p| p.path.as_str()).collect()
    }

    fn pins_dirty() -> DirtyFields {
        DirtyFields {
            pins: true,
            ..Default::default()
        }
    }

    /// Contents of every backup this module may have made next to `p`, oldest first.
    fn backup_contents(p: &Path) -> Vec<Vec<u8>> {
        let mut names: Vec<PathBuf> = fs::read_dir(p.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|f| f.to_string_lossy().contains(".corrupt"))
            .collect();
        names.sort();
        names.iter().map(|f| fs::read(f).unwrap()).collect()
    }

    #[test]
    fn one_bad_value_costs_only_that_value() {
        let dir = test_dir("bad");
        let p = dir.join("settings.json");
        let raw = r#"{"version":1,"show_hidden":"yes","compact_rows":true,"view_mode":"Hologram",
            "placement":{"x":5,"y":6,"width":"wide","height":700,"maximized":true},
            "pins":[{"label":"A","path":"C:\\A"},7,{"label":3,"path":"C:\\B"},{"label":"lost"}],
            "pins_seeded":true,"col_widths_dip":[1,"x",3,4],
            "folder_sorts":{"c:\\a":{"column":"Size","direction":"Descending"},"c:\\b":{"column":"Smell"}},
            "everything_custom_path":"C:\\e.exe","last_session_tabs":null}"#;
        fs::write(&p, raw).unwrap();
        let loaded = load_settings(Some(p.clone()));
        let s = &loaded.settings;
        assert!(loaded.notice.is_some());
        assert!(s.compact_rows && s.pins_seeded && !s.show_hidden);
        assert_eq!(s.view_mode, FolderViewMode::Detailed);
        assert_eq!((s.placement.x, s.placement.y), (5, 6));
        assert_eq!((s.placement.width, s.placement.height), (1080, 700));
        assert!(s.placement.maximized);
        assert_eq!(s.pins, vec![pin(r"C:\A"), pin(r"C:\B")]);
        assert_eq!(s.col_widths_dip, Settings::default().col_widths_dip);
        assert_eq!(s.folder_sorts.keys().collect::<Vec<_>>(), [r"c:\a"]);
        assert_eq!(s.everything_custom_path, r"C:\e.exe");

        // Saving keeps everything readable, and the damaged original is backed up only once.
        let mut wanted = s.clone();
        wanted.show_hidden = true;
        save_from(
            &p,
            s,
            &wanted,
            DirtyFields {
                show_hidden: true,
                ..Default::default()
            },
        );
        assert_eq!(backup_contents(&p), [raw.as_bytes()]);
        let again = load_settings(Some(p.clone()));
        assert!(again.notice.is_none());
        assert_eq!(again.settings, wanted);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn byte_order_mark_is_accepted() {
        let dir = test_dir("bom");
        let p = dir.join("settings.json");
        fs::write(&p, "\u{feff}{\"compact_rows\":true}").unwrap();
        let loaded = load_settings(Some(p.clone()));
        assert!(loaded.settings.compact_rows);
        assert!(loaded.notice.is_none());
        assert!(backup_contents(&p).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_damaged_file_is_backed_up_and_old_backups_are_limited() {
        let dir = test_dir("backups");
        let p = dir.join("settings.json");
        // None of these names is one of our dated backups, so they must all stay.
        let foreign = [
            "settings.json.corrupt",
            "settings.json.corrupt-mine",
            "settings.json.corrupt-20200101-000000-0000",
            "settings.json.corrupt-2020010a-000000-000",
            "other.json.corrupt-20200101-000000-000",
        ];
        for name in foreign {
            fs::write(dir.join(name), b"keep").unwrap();
        }
        let folder = dir.join("settings.json.corrupt-20200101-000000-001");
        fs::create_dir(&folder).unwrap();
        for i in 0..MAX_BACKUPS + 3 {
            let broken = format!("{{ broken {i}");
            fs::write(&p, &broken).unwrap();
            assert!(load_settings(Some(p.clone())).notice.is_some());
            load_settings(Some(p.clone()));
            let ours = dated_backups(&p);
            assert_eq!(ours.len(), (i + 1).min(MAX_BACKUPS));
            assert_eq!(fs::read(ours.last().unwrap()).unwrap(), broken.as_bytes());
        }
        for name in foreign {
            assert_eq!(fs::read(dir.join(name)).unwrap(), b"keep", "{name}");
        }
        assert!(folder.is_dir());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn damaged_file_is_not_replaced_when_the_backup_fails() {
        let dir = test_dir("nobackup");
        // The dated backup name would be longer than a file name may be.
        let p = dir.join(format!("{}.json", "s".repeat(240)));
        fs::write(&p, "{ broken").unwrap();
        let local = Settings::default();
        let err = try_save_from(&p, &local, &local, pins_dirty()).unwrap_err();
        assert!(err.starts_with("Back up"), "{err}");
        assert_eq!(fs::read(&p).unwrap(), b"{ broken");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_windows_merge_pins_and_folder_sorts() {
        let dir = test_dir("merge");
        let p = dir.join("settings.json");
        let size = SortSpec {
            column: SortColumn::Size,
            direction: SortDirection::Descending,
        };
        let start = Settings {
            pins: vec![pin(r"C:\A"), pin(r"C:\B"), pin(r"C:\C")],
            pins_seeded: true,
            folder_sorts: BTreeMap::from([("a".into(), size), ("b".into(), size)]),
            ..Default::default()
        };
        let dirty = DirtyFields {
            folder_sorts: true,
            ..pins_dirty()
        };
        save_from(&p, &Settings::default(), &start, dirty);

        // One window pins D after A and sorts folder c. The other removes B and forgets sort a.
        let mut one = start.clone();
        one.pins.insert(1, pin(r"C:\D"));
        one.folder_sorts.insert("c".into(), size);
        let mut two = start.clone();
        two.pins.remove(1);
        two.folder_sorts.remove("a");
        save_from(&p, &start, &one, dirty);
        save_from(&p, &start, &two, dirty);
        let merged = load_settings(Some(p.clone())).settings;
        assert_eq!(pin_paths(&merged), [r"C:\A", r"C:\D", r"C:\C"]);
        assert_eq!(merged.folder_sorts.keys().collect::<Vec<_>>(), ["b", "c"]);

        // The first window still shows B. Moving C to the front must not bring B back.
        let mut moved = one.clone();
        let c = moved.pins.pop().unwrap();
        moved.pins.insert(0, c);
        save_from(&p, &one, &moved, dirty);
        let merged = load_settings(Some(p.clone())).settings;
        assert_eq!(pin_paths(&merged), [r"C:\C", r"C:\A", r"C:\D"]);
        assert_eq!(merged.folder_sorts.keys().collect::<Vec<_>>(), ["b", "c"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn locked_file_is_neither_damaged_nor_replaced_with_defaults() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = test_dir("locked");
        let p = dir.join("settings.json");
        let mine = Settings {
            pins: vec![pin(r"C:\Mine")],
            pins_seeded: true,
            compact_rows: true,
            column_widths_dip: BTreeMap::from([("System.Size".into(), 90)]),
            ..Default::default()
        };
        fs::write(&p, serde_json::to_string(&mine).unwrap()).unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&p)
            .unwrap();
        let loaded = load_settings(Some(p.clone()));
        assert!(loaded.notice.is_some());
        // The window must not add its first-run pins to a list it could not read.
        assert!(loaded.settings.pins_seeded);
        let mut wanted = loaded.settings.clone();
        wanted.pins.push(pin(r"C:\New"));
        wanted.column_widths_dip.insert("System.Kind".into(), 70);
        let dirty = DirtyFields {
            col_widths_dip: true,
            ..pins_dirty()
        };
        assert!(try_save_from(&p, &loaded.settings, &wanted, dirty).is_err());
        drop(lock);
        assert!(backup_contents(&p).is_empty());
        save_from(&p, &loaded.settings, &wanted, dirty);
        let after = load_settings(Some(p.clone())).settings;
        assert!(after.compact_rows);
        assert_eq!(pin_paths(&after), [r"C:\Mine", r"C:\New"]);
        assert_eq!(after.column_widths_dip.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn merged_pins_match_the_window_when_no_other_window_saved() {
        let pins = |names: &str| -> Vec<PinEntry> {
            names.chars().map(|c| pin(&format!("C:\\{c}"))).collect()
        };
        let merged = |disk: &str, loaded: &str, wanted: &str| -> String {
            let mut disk = pins(disk);
            merge_pins(&mut disk, &pins(loaded), &pins(wanted));
            disk.iter().map(|p| p.label.as_str()).collect()
        };
        // disk, loaded, wanted, expected
        for (disk, loaded, wanted, expected) in [
            ("ABC", "ABC", "CXBA", "CXBA"),
            ("AA", "AA", "A", "A"),
            // Another window added Z.
            ("ZABC", "ABC", "CBA", "ZCBA"),
            ("ABZC", "ABC", "ABXC", "ABXZC"),
            ("ABCZ", "ABC", "XABC", "XABCZ"),
            // Another window removed everything this window knew, and added Z.
            ("Z", "ABC", "ABXC", "ZX"),
            ("", "ABC", "CBA", ""),
            // Both windows added X.
            ("ABX", "AB", "XAB", "ABX"),
            // Another window changed the order, this one only added.
            ("CBA", "ABC", "ABCX", "CXBA"),
        ] {
            let got = merged(disk, loaded, wanted);
            assert_eq!(got, expected, "{disk} {loaded} {wanted}");
        }
    }

    #[test]
    fn closing_window_does_not_undo_reopen_tabs_switched_off_elsewhere() {
        let dir = test_dir("tabs");
        let p = dir.join("settings.json");
        let on = Settings {
            reopen_previous_tabs: true,
            last_session_tabs: vec![r"C:\A".into()],
            ..Default::default()
        };
        let tabs = DirtyFields {
            session_tabs: true,
            ..Default::default()
        };
        save_from(&p, &Settings::default(), &on, tabs);
        save_from(&p, &on, &on, tabs);
        assert_eq!(load_settings(Some(p.clone())).settings, on);
        let off = Settings {
            reopen_previous_tabs: false,
            ..on.clone()
        };
        save_from(&p, &on, &off, tabs);
        save_from(&p, &on, &on, tabs);
        let after = load_settings(Some(p)).settings;
        assert!(!after.reopen_previous_tabs);
        assert!(after.last_session_tabs.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn merged_folder_sorts_stay_within_the_limit() {
        let dir = test_dir("cap");
        let p = dir.join("settings.json");
        let full = Settings {
            folder_sorts: (0..MAX_FOLDER_SORTS)
                .map(|i| (format!("d{i:02}"), SortSpec::default()))
                .collect(),
            ..Default::default()
        };
        let mut one_more = Settings::default();
        one_more
            .folder_sorts
            .insert("a".into(), SortSpec::default());
        let dirty = DirtyFields {
            folder_sorts: true,
            ..Default::default()
        };
        save_from(&p, &Settings::default(), &full, dirty);
        save_from(&p, &Settings::default(), &one_more, dirty);
        let sorts = load_settings(Some(p)).settings.folder_sorts;
        assert_eq!(sorts.len(), MAX_FOLDER_SORTS);
        assert!(sorts.contains_key("a") && !sorts.contains_key("d00"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_or_broken_file_is_rebuilt_from_the_running_window() {
        let dir = test_dir("rebuild");
        let p = dir.join("settings.json");
        let loaded = Settings {
            compact_rows: true,
            pins: vec![pin(r"C:\A"), pin(r"C:\B")],
            pins_seeded: true,
            ..Default::default()
        };
        let mut wanted = loaded.clone();
        wanted.pins.push(pin(r"C:\C"));
        save_from(&p, &loaded, &wanted, pins_dirty());
        assert_eq!(load_settings(Some(p.clone())).settings, wanted);
        fs::write(&p, "").unwrap();
        save_from(&p, &loaded, &wanted, pins_dirty());
        assert_eq!(load_settings(Some(p.clone())).settings, wanted);
        assert_eq!(backup_contents(&p), [b""]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saver_repeats_failed_saves_and_keeps_changes_until_they_are_written() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = test_dir("saver");
        let p = dir.join("settings.json");
        fs::write(&p, "{}").unwrap();
        let loaded = load_settings(Some(p.clone())).settings;
        let (tx, errors) = std::sync::mpsc::channel();
        let saver = SettingsSaver::start(p.clone(), loaded.clone(), move || {
            let _ = tx.send(());
        })
        .unwrap();

        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&p)
            .unwrap();
        let mut local = loaded;
        local.compact_rows = true;
        let compact = DirtyFields {
            compact_rows: true,
            ..Default::default()
        };
        saver.submit(local.clone(), compact, true);
        assert!(errors.recv_timeout(Duration::from_secs(10)).is_ok());
        assert!(saver.last_error().unwrap().contains("Cannot read"));
        assert!(saver.flush(Duration::from_millis(300)).is_err());
        // A later change to another field goes out together with the failed one.
        local.pins.push(pin(r"C:\A"));
        saver.submit(local.clone(), pins_dirty(), false);
        drop(lock);
        saver.flush(Duration::from_secs(10)).unwrap();
        let after = load_settings(Some(p.clone())).settings;
        assert!(after.compact_rows);
        assert_eq!(after.pins, local.pins);

        // The saved pins are the new starting point: removing one removes it from the file.
        local.pins.clear();
        saver.submit(local, pins_dirty(), false);
        saver.flush(Duration::from_secs(10)).unwrap();
        assert!(load_settings(Some(p)).settings.pins.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saver_debounces_and_never_waits_for_a_hanging_disk() {
        let (started_tx, started) = std::sync::mpsc::channel();
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let saver = SettingsSaver::start_with(
            Settings::default(),
            || {},
            move |_: &Settings, local: &Settings, dirty: DirtyFields| {
                let _ = started_tx.send((local.nav_pane_width_dip, dirty));
                let _ = gate.recv();
                Ok(())
            },
        )
        .unwrap();
        let width = DirtyFields {
            nav_pane_width_dip: true,
            ..Default::default()
        };
        let submit = |w: i32| {
            let local = Settings {
                nav_pane_width_dip: w,
                ..Default::default()
            };
            saver.submit(local, width, false);
        };
        let wait = Duration::from_secs(10);
        for w in 200..250 {
            submit(w);
        }
        assert_eq!(started.recv_timeout(wait).unwrap().0, 249);

        // The first write hangs. Handing over more changes returns at once, waiting is bounded.
        let begin = Instant::now();
        submit(300);
        assert!(saver.flush(Duration::from_millis(100)).is_err());
        assert!(begin.elapsed() < Duration::from_secs(2));

        // The value that changed during the write is written after it.
        release.send(()).unwrap();
        let (value, dirty) = started.recv_timeout(wait).unwrap();
        assert_eq!(value, 300);
        assert!(dirty.nav_pane_width_dip);
        release.send(()).unwrap();
        saver.flush(wait).unwrap();
        assert!(started.try_recv().is_err());

        // Dropping the saver still writes what was handed over.
        submit(310);
        drop(saver);
        assert_eq!(started.recv_timeout(wait).unwrap().0, 310);
        release.send(()).unwrap();
    }

    #[test]
    fn fields_saved_together_are_merged_one_by_one() {
        let dir = test_dir("groups");
        let p = dir.join("settings.json");
        let start = Settings {
            pins_seeded: true,
            ..Default::default()
        };
        let dirty = DirtyFields {
            companions: true,
            col_widths_dip: true,
            ..pins_dirty()
        };
        save_from(&p, &Settings::default(), &start, dirty);
        let one = Settings {
            lightpad_mode: EverythingMode::Custom,
            lightpad_custom_path: r"C:\lp.exe".into(),
            col_widths_dip: [400, 190, 175, 110],
            ..start.clone()
        };
        let two = Settings {
            lightframe_mode: EverythingMode::Custom,
            lightframe_custom_path: r"C:\lf.exe".into(),
            col_widths_dip: [320, 190, 175, 90],
            ..start.clone()
        };
        save_from(&p, &start, &one, dirty);
        save_from(&p, &start, &two, dirty);
        let expected = Settings {
            lightframe_mode: two.lightframe_mode,
            lightframe_custom_path: two.lightframe_custom_path.clone(),
            col_widths_dip: [400, 190, 175, 90],
            ..one
        };
        assert_eq!(load_settings(Some(p)).settings, expected);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saver_writes_a_grouped_field_that_is_changed_and_changed_back() {
        let dir = test_dir("back");
        let p = dir.join("settings.json");
        let start = Settings::default();
        let saver = SettingsSaver::start(p.clone(), start.clone(), || {}).unwrap();
        let dirty = DirtyFields {
            companions: true,
            everything: true,
            col_widths_dip: true,
            session_tabs: true,
            ..Default::default()
        };
        let mut changed = start.clone();
        changed.lightpad_mode = EverythingMode::Disabled;
        changed.lightframe_mode = EverythingMode::Disabled;
        changed.everything_mode = EverythingMode::Disabled;
        changed.col_widths_dip = [1, 2, 3, 4];
        changed.reopen_previous_tabs = true;
        for wanted in [changed, start] {
            saver.submit(wanted.clone(), dirty, true);
            saver.flush(Duration::from_secs(10)).unwrap();
            assert_eq!(load_settings(Some(p.clone())).settings, wanted);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn first_run_pins_are_not_added_to_a_list_the_user_already_has() {
        let dir = test_dir("seeds");
        let p = dir.join("settings.json");
        fs::write(&p, "{ broken").unwrap();
        let loaded = load_settings(Some(p.clone())).settings;
        assert!(!loaded.pins_seeded);
        let seeds = vec![pin(r"C:\Desktop"), pin(r"C:\Music")];
        let mut wanted = loaded.clone();
        wanted.pins = seeds.clone();
        wanted.first_run_pins = seeds;
        wanted.pins_seeded = true;
        wanted.pins.push(pin(r"C:\Added"));

        // The file is good again before the window saves.
        let mine = Settings {
            pins: vec![pin(r"C:\Mine")],
            pins_seeded: true,
            ..Default::default()
        };
        fs::write(&p, serde_json::to_string(&mine).unwrap()).unwrap();
        save_from(&p, &loaded, &wanted, pins_dirty());
        let after = load_settings(Some(p.clone())).settings;
        assert_eq!(pin_paths(&after), [r"C:\Mine", r"C:\Added"]);

        // A real first run keeps them, whether the file is missing, broken or has no pins yet.
        for content in [None, Some("{ broken"), Some("{}"), Some(r#"{"pins":[]}"#)] {
            let _ = fs::remove_file(&p);
            if let Some(content) = content {
                fs::write(&p, content).unwrap();
            }
            save_from(&p, &loaded, &wanted, pins_dirty());
            let after = load_settings(Some(p.clone())).settings;
            assert_eq!(after.pins, wanted.pins, "{content:?}");
            assert!(after.pins_seeded);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn lasting_save_errors_are_reported_again_after_new_changes_only() {
        let (attempt_tx, attempts) = std::sync::mpsc::channel();
        let (tx, reports) = std::sync::mpsc::channel();
        let saver = SettingsSaver::start_with(
            Settings::default(),
            move || {
                let _ = tx.send(());
            },
            move |_: &Settings, _: &Settings, _| {
                let _ = attempt_tx.send(Instant::now());
                Err("disk full".into())
            },
        )
        .unwrap();
        let wait = Duration::from_secs(10);
        let count = || reports.try_iter().count();
        saver.submit(Settings::default(), pins_dirty(), true);
        let times: Vec<Instant> = (0..4)
            .map(|_| attempts.recv_timeout(wait).unwrap())
            .collect();
        for pair in times.windows(2) {
            assert!(pair[1] - pair[0] < Duration::from_secs(3));
        }
        assert_eq!(count(), 1, "background retries must not nag");
        assert_eq!(saver.last_error().as_deref(), Some("disk full"));

        for _ in 0..2 {
            saver.submit(Settings::default(), pins_dirty(), true);
            assert!(reports.recv_timeout(wait).is_ok());
            assert_eq!(saver.last_error().as_deref(), Some("disk full"));
        }
    }

    #[test]
    fn save_error_is_shown_beside_another_notice() {
        assert_eq!(notice_with_error(None, "Bad disk."), "Bad disk.");
        let both = notice_with_error(Some("Moved 1 item.".into()), "Bad disk.");
        assert_eq!(both, "Bad disk. Moved 1 item.");
        assert_eq!(notice_with_error(Some(both.clone()), "Bad disk."), both);
    }
}
