use crate::model::location::WidePath;
use crate::model::sort::{SortColumn, SortDirection, SortSpec};
use crate::update::UpdateChannel;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{CloseHandle, HANDLE, RECT, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect,
};
use windows::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::core::PCWSTR;

const MAX_SETTINGS_BYTES: u64 = 256 * 1024;
const SETTINGS_MUTEX_NAME: &str = "Local\\LightCommander.SettingsLock\0";
pub const MAX_FOLDER_SORTS: usize = 64;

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
    pub nav_pane_visible: bool,
    pub nav_pane_width_dip: i32,
    pub compact_rows: bool,
    pub view_mode: FolderViewMode,
    pub show_hidden: bool,
    pub col_widths_dip: [i32; 4],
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
            nav_pane_visible: true,
            nav_pane_width_dip: 212,
            compact_rows: false,
            view_mode: FolderViewMode::Detailed,
            show_hidden: false,
            col_widths_dip: [320, 190, 175, 110],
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
    pub col_widths_dip: bool,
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
            || self.col_widths_dip
            || self.default_sort
            || self.folder_sorts
            || self.everything
            || self.companions
            || self.update_channel
            || self.default_explorer
            || self.search_use_everything_index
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
        if written.col_widths_dip {
            self.col_widths_dip = false;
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

pub fn load_settings(override_path: Option<PathBuf>) -> LoadedSettings {
    let path = override_path
        .or_else(default_settings_path)
        .unwrap_or_else(|| PathBuf::from("settings.json"));

    let mut notice = None;
    let settings = if path.exists() {
        match fs::metadata(&path) {
            Ok(meta) if meta.len() > MAX_SETTINGS_BYTES => {
                notice =
                    Some("Settings file exceeded size limit; using session defaults.".to_string());
                Settings::default()
            }
            Ok(_) => match fs::read_to_string(&path) {
                Ok(raw) => match serde_json::from_str::<Settings>(&raw) {
                    Ok(mut s) => {
                        s.nav_pane_width_dip = s.nav_pane_width_dip.clamp(140, 480);
                        s
                    }
                    Err(_) => {
                        preserve_corrupt_file(&path);
                        notice = Some(
                            "Settings file was malformed; preserved a backup and loaded defaults."
                                .to_string(),
                        );
                        Settings::default()
                    }
                },
                Err(_) => {
                    notice = Some("Could not read settings; using session defaults.".to_string());
                    Settings::default()
                }
            },
            Err(_) => Settings::default(),
        }
    } else {
        Settings::default()
    };

    LoadedSettings {
        settings,
        path,
        notice,
    }
}

fn preserve_corrupt_file(path: &Path) {
    let corrupt_path = path.with_extension("json.corrupt");
    if !corrupt_path.exists() {
        let _ = fs::copy(path, &corrupt_path);
    }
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

/// Merge only touched fields under a per-user named mutex and replace atomically.
pub fn save_settings_merged(
    path: &Path,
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

    // Re-read existing valid settings on disk before merging so concurrent windows don't clobber each other.
    // A file over the cap is left untouched. A malformed file is preserved as .corrupt before defaults are used.
    let mut base = if path.exists() {
        let meta =
            fs::metadata(path).map_err(|e| format!("Cannot read settings for merge: {e}"))?;
        if meta.len() > MAX_SETTINGS_BYTES {
            return Err(
                "Settings file exceeded the size limit; left the file unchanged.".to_string(),
            );
        }
        match fs::read_to_string(path) {
            Ok(raw) => match serde_json::from_str::<Settings>(&raw) {
                Ok(parsed) => parsed,
                Err(_) => {
                    preserve_corrupt_file(path);
                    Settings::default()
                }
            },
            Err(e) => return Err(format!("Cannot read settings for merge: {e}")),
        }
    } else {
        Settings::default()
    };

    base.version = 1;
    if dirty.placement {
        base.placement = local.placement.clone();
    }
    if dirty.pins {
        base.pins = local.pins.clone();
        base.pins_seeded = local.pins_seeded;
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
    if dirty.col_widths_dip {
        base.col_widths_dip = local.col_widths_dip;
    }
    if dirty.default_sort {
        base.default_sort = local.default_sort;
    }
    if dirty.folder_sorts {
        base.folder_sorts = local.folder_sorts.clone();
    }
    if dirty.everything {
        base.everything_mode = local.everything_mode;
        base.everything_custom_path = local.everything_custom_path.clone();
    }
    if dirty.companions {
        base.lightpad_mode = local.lightpad_mode;
        base.lightpad_custom_path = local.lightpad_custom_path.clone();
        base.lightframe_mode = local.lightframe_mode;
        base.lightframe_custom_path = local.lightframe_custom_path.clone();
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
    {
        let mut f =
            fs::File::create(&tmp_path).map_err(|e| format!("Create temp settings: {e}"))?;
        f.write_all(json.as_bytes())
            .map_err(|e| format!("Write temp settings: {e}"))?;
        f.sync_all()
            .map_err(|e| format!("Flush temp settings: {e}"))?;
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

/// Clamp restored window bounds to the nearest monitor work area.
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
            let work_w = (work.right - work.left).max(min_w);
            let work_h = (work.bottom - work.top).max(min_h);
            let clamped_w = w.min(work_w);
            let clamped_h = h.min(work_h);
            let clamped_x = x.clamp(work.left, work.right - clamped_w);
            let clamped_y = y.clamp(work.top, work.bottom - clamped_h);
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

        // 1. Corrupt settings: loads defaults and preserves .corrupt backup
        fs::write(&p, "{ broken json !!!").unwrap();
        let loaded = load_settings(Some(p.clone()));
        assert!(loaded.notice.is_some());
        assert_eq!(loaded.settings.version, 1);
        assert!(p.with_extension("json.corrupt").exists());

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
        assert!(!p.with_extension("json.corrupt").exists());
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
        save_settings_merged(&p, &other_window, dirty).unwrap();
        let loaded = load_settings(Some(p));
        assert_eq!(loaded.settings.pins, with_pin.pins);
        assert_eq!(loaded.settings.placement.x, 12);
        let _ = fs::remove_dir_all(&dir);
    }
}
