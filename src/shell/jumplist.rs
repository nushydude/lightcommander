use crate::fs::drives::{DriveInfo, KnownFolderSeed};
use crate::settings::PinEntry;
use windows::Win32::Foundation::{E_ACCESSDENIED, PROPERTYKEY};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemAlloc};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::Common::{IObjectArray, IObjectCollection};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    DestinationList, EnumerableObjectCollection, ICustomDestinationList, IShellLinkW, ShellLink,
};
use windows::core::{GUID, Interface, PCWSTR, PWSTR};

pub const APP_USER_MODEL_ID: &str = "LightCommander.App";
#[cfg(test)]
const TEST_APP_USER_MODEL_ID: &str = "LightCommander.Tests";
const DEFAULT_SLOTS: usize = 16;
const TITLE_CHARS: usize = 80;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JumpKind {
    PinOpen,
    Drive,
    Folder,
    Unpin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JumpItem {
    pub kind: JumpKind,
    pub title: String,
    pub path: String,
    pub arguments: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JumpListPlan {
    pub pinned: Vec<JumpItem>,
    pub drives: Vec<JumpItem>,
    pub folders: Vec<JumpItem>,
    pub tasks: Vec<JumpItem>,
}

impl JumpListPlan {
    #[cfg(test)]
    pub fn slot_count(&self) -> usize {
        self.pinned.len() + self.drives.len() + self.folders.len() + self.tasks.len()
    }

    /// Flatten planned categories into user tasks when Windows disables custom
    /// Jump List categories (`Start_TrackDocs = 0` -> `AppendCategory` returns
    /// `E_ACCESSDENIED`). Preserves pinned -> drives -> folders -> tasks order.
    pub fn fallback_user_tasks(&self) -> Vec<JumpItem> {
        let mut out = Vec::with_capacity(
            self.pinned.len() + self.drives.len() + self.folders.len() + self.tasks.len(),
        );
        out.extend(self.pinned.iter().cloned());
        out.extend(self.drives.iter().cloned());
        out.extend(self.folders.iter().cloned());
        out.extend(self.tasks.iter().cloned());
        out
    }
}

#[derive(Clone, Debug)]
pub struct JumpListInput {
    pub pins: Vec<(String, String)>,
    pub drives: Vec<(String, String)>,
    pub folders: Vec<(String, String)>,
    pub max_slots: u32,
}

pub fn plan_jump_list(input: &JumpListInput) -> JumpListPlan {
    let max_slots = if input.max_slots == 0 {
        DEFAULT_SLOTS
    } else {
        input.max_slots as usize
    };
    let mut seen: Vec<String> = Vec::new();
    let mut pins: Vec<(String, String)> = Vec::new();
    for (label, path) in &input.pins {
        let path = normalize_jump_path(path);
        if path.is_empty() || seen.iter().any(|seen| paths_equal_jump(seen, &path)) {
            continue;
        }
        seen.push(path.clone());
        pins.push((clip_title(label), path));
    }
    let drives: Vec<(String, String)> = input
        .drives
        .iter()
        .filter_map(|(title, path)| {
            let path = normalize_jump_path(path);
            if path.is_empty() {
                None
            } else {
                Some((clip_title(title), path))
            }
        })
        .collect();
    let folders: Vec<(String, String)> = input
        .folders
        .iter()
        .filter_map(|(title, path)| {
            let path = normalize_jump_path(path);
            if path.is_empty() || pins.iter().any(|(_, pin)| paths_equal_jump(pin, &path)) {
                None
            } else {
                Some((clip_title(title), path))
            }
        })
        .collect();

    let reserved = usize::from(!drives.is_empty()) + usize::from(!folders.is_empty());
    let pin_budget = max_slots.saturating_sub(reserved.min(max_slots / 2));
    let pin_open = pins.len().min(pin_budget);
    let remain = max_slots.saturating_sub(pin_open);
    let drive_n = if drives.is_empty() {
        0
    } else if folders.is_empty() {
        drives.len().min(remain)
    } else {
        drives.len().min(remain.div_ceil(2))
    };
    let folder_n = folders.len().min(remain.saturating_sub(drive_n));
    let leftover = remain.saturating_sub(drive_n + folder_n);
    let drive_n = (drive_n + leftover).min(drives.len());

    JumpListPlan {
        pinned: jump_items(JumpKind::PinOpen, &pins[..pin_open]),
        drives: jump_items(JumpKind::Drive, &drives[..drive_n]),
        folders: jump_items(JumpKind::Folder, &folders[..folder_n]),
        tasks: Vec::new(),
    }
}

fn jump_items(kind: JumpKind, rows: &[(String, String)]) -> Vec<JumpItem> {
    rows.iter()
        .map(|(label, path)| {
            let title = if kind == JumpKind::Unpin {
                clip_title(&format!("Unpin {label}"))
            } else {
                label.clone()
            };
            JumpItem {
                kind,
                title,
                arguments: format_jump_arguments(kind, path),
                path: path.clone(),
            }
        })
        .collect()
}

pub fn clip_title(title: &str) -> String {
    let mut out = String::new();
    for ch in title.trim().chars().take(TITLE_CHARS) {
        out.push(ch);
    }
    if out.is_empty() {
        "Folder".to_string()
    } else {
        out
    }
}

pub fn normalize_jump_path(path: &str) -> String {
    let trimmed = path.trim().trim_matches('"').trim();
    let trimmed = trimmed.trim_end_matches(['\\', '/']);
    if trimmed.len() == 2 && trimmed.as_bytes().get(1) == Some(&b':') {
        format!("{trimmed}\\")
    } else {
        trimmed.to_string()
    }
}

pub fn paths_equal_jump(a: &str, b: &str) -> bool {
    normalize_jump_path(a).eq_ignore_ascii_case(&normalize_jump_path(b))
}

pub fn format_jump_arguments(kind: JumpKind, path: &str) -> String {
    let norm = normalize_jump_path(path);
    let flag = match kind {
        JumpKind::PinOpen => "--jump-pin",
        JumpKind::Unpin => "--unpin-folder",
        JumpKind::Drive | JumpKind::Folder => "--jump",
    };
    let arg = if norm.chars().any(char::is_whitespace) {
        format!("\"{}\"", norm.trim_end_matches('\\'))
    } else {
        norm
    };
    format!("{flag} {arg}")
}

pub fn parse_jump_arguments(args: &str) -> Option<(JumpKind, String)> {
    let args = args.trim();
    let (flag, rest) = if let Some(rest) = args.strip_prefix("--jump-pin") {
        (JumpKind::PinOpen, rest)
    } else if let Some(rest) = args.strip_prefix("--unpin-folder") {
        (JumpKind::Unpin, rest)
    } else {
        let rest = args.strip_prefix("--jump")?;
        (JumpKind::Drive, rest)
    };
    if !rest.is_empty() && !rest.starts_with(|c: char| c.is_whitespace()) {
        return None;
    }
    let path = normalize_jump_path(rest);
    if path.is_empty() {
        None
    } else {
        Some((flag, path))
    }
}

/// Pin paths the shell dropped because the user removed the pinned destination.
pub fn unpin_paths_from_removed(arguments: &[String], pins: &[(String, String)]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for arg in arguments {
        let Some((kind, path)) = parse_jump_arguments(arg) else {
            continue;
        };
        if kind != JumpKind::PinOpen {
            continue;
        }
        if pins.iter().any(|(_, pin)| paths_equal_jump(pin, &path))
            && !out.iter().any(|seen| paths_equal_jump(seen, &path))
        {
            out.push(path);
        }
    }
    out
}

pub fn removed_unpin_tasks_need_reset(arguments: &[String], plan: &JumpListPlan) -> bool {
    arguments.iter().any(|arg| {
        let Some((JumpKind::Unpin, path)) = parse_jump_arguments(arg) else {
            return false;
        };
        plan.tasks
            .iter()
            .any(|task| paths_equal_jump(&task.path, &path))
    })
}

/// Filter out any destinations (pins, drives, or known folders) that the user removed
/// via Windows' "Remove from this list" action (`poaRemoved`).
pub fn filter_removed_destinations(
    input: &JumpListInput,
    removed_args: &[String],
) -> (JumpListInput, Vec<String>) {
    let dropped_pins = unpin_paths_from_removed(removed_args, &input.pins);
    let mut removed_jumps: Vec<String> = Vec::new();
    for arg in removed_args {
        if let Some((JumpKind::Drive | JumpKind::Folder, path)) = parse_jump_arguments(arg)
            && !removed_jumps
                .iter()
                .any(|seen| paths_equal_jump(seen, &path))
        {
            removed_jumps.push(path);
        }
    }
    let mut kept = input.clone();
    kept.pins
        .retain(|(_, path)| !dropped_pins.iter().any(|gone| paths_equal_jump(gone, path)));
    kept.drives.retain(|(_, path)| {
        !removed_jumps
            .iter()
            .any(|gone| paths_equal_jump(gone, path))
    });
    kept.folders.retain(|(_, path)| {
        !removed_jumps
            .iter()
            .any(|gone| paths_equal_jump(gone, path))
    });
    (kept, dropped_pins)
}

struct ListAbortGuard<'a> {
    list: &'a ICustomDestinationList,
    active: bool,
}

impl Drop for ListAbortGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            unsafe {
                let _ = self.list.AbortList();
            }
        }
    }
}

pub fn commit_jump_list(
    exe: &[u16],
    pins: &[PinEntry],
    drives: &[DriveInfo],
    folders: &[KnownFolderSeed],
) -> Result<Vec<String>, String> {
    let input = JumpListInput {
        pins: pins
            .iter()
            .map(|pin| (pin.label.clone(), pin.path.clone()))
            .collect(),
        drives: drives
            .iter()
            .map(|drive| (drive.list_name(), drive.root.to_string_lossy()))
            .collect(),
        folders: folders
            .iter()
            .map(|folder| (folder.name.to_string(), folder.path.to_string_lossy()))
            .collect(),
        max_slots: 0,
    };
    commit_jump_list_for_app(APP_USER_MODEL_ID, exe, &input)
}

fn commit_jump_list_for_app(
    app_id: &str,
    exe: &[u16],
    input: &JumpListInput,
) -> Result<Vec<String>, String> {
    let app_z = wide_z(app_id);
    let list: ICustomDestinationList = unsafe {
        CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("Destination list: {e}"))?
    };
    unsafe {
        list.SetAppID(PCWSTR(app_z.as_ptr()))
            .map_err(|e| format!("Jump list app id: {e}"))?;
    }
    let mut slots = 0u32;
    let removed: IObjectArray = unsafe {
        list.BeginList(&mut slots)
            .map_err(|e| format!("Begin jump list: {e}"))?
    };
    let mut abort_guard = ListAbortGuard {
        list: &list,
        active: true,
    };
    let removed_args = removed_arguments(&removed);
    let (mut kept, dropped) = filter_removed_destinations(input, &removed_args);
    kept.max_slots = slots;
    let mut plan = plan_jump_list(&kept);
    if removed_unpin_tasks_need_reset(&removed_args, &plan) {
        abort_guard.active = false;
        unsafe {
            list.AbortList()
                .map_err(|e| format!("Abort jump list: {e}"))?;
            list.DeleteList(PCWSTR(app_z.as_ptr()))
                .map_err(|e| format!("Reset jump list: {e}"))?;
            list.SetAppID(PCWSTR(app_z.as_ptr()))
                .map_err(|e| format!("Jump list app id: {e}"))?;
        }
        let mut slots = 0u32;
        let _removed: IObjectArray = unsafe {
            list.BeginList(&mut slots)
                .map_err(|e| format!("Begin jump list: {e}"))?
        };
        abort_guard.active = true;
        kept.max_slots = slots;
        plan = plan_jump_list(&kept);
    }
    let mut categories_denied = false;
    for (name, items) in [
        ("Pinned folders", &plan.pinned),
        ("Drives", &plan.drives),
        ("Folders", &plan.folders),
    ] {
        if append_category(&list, name, items, exe, app_id)? == CategoryAppend::AccessDenied {
            categories_denied = true;
            break;
        }
    }
    if categories_denied {
        let fallback_tasks = plan.fallback_user_tasks();
        if !fallback_tasks.is_empty() {
            let tasks = object_collection(&fallback_tasks, exe, app_id)?;
            unsafe {
                list.AddUserTasks(&tasks)
                    .map_err(|e| format!("Jump list fallback tasks: {e}"))?;
            }
        }
    } else if !plan.tasks.is_empty() {
        let tasks = object_collection(&plan.tasks, exe, app_id)?;
        unsafe {
            list.AddUserTasks(&tasks)
                .map_err(|e| format!("Jump list tasks: {e}"))?;
        }
    }
    unsafe {
        list.CommitList()
            .map_err(|e| format!("Commit jump list: {e}"))?;
    }
    abort_guard.active = false;
    Ok(dropped)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CategoryAppend {
    Appended,
    AccessDenied,
}

fn append_category(
    list: &ICustomDestinationList,
    name: &str,
    items: &[JumpItem],
    exe: &[u16],
    app_id: &str,
) -> Result<CategoryAppend, String> {
    if items.is_empty() {
        return Ok(CategoryAppend::Appended);
    }
    let collection = object_collection(items, exe, app_id)?;
    let name_z = wide_z(name);
    match unsafe { list.AppendCategory(PCWSTR(name_z.as_ptr()), &collection) } {
        Ok(()) => Ok(CategoryAppend::Appended),
        Err(err) if err.code() == E_ACCESSDENIED => Ok(CategoryAppend::AccessDenied),
        Err(err) => Err(format!("Jump list category {name}: {err}")),
    }
}

fn object_collection(
    items: &[JumpItem],
    exe: &[u16],
    app_id: &str,
) -> Result<IObjectArray, String> {
    let collection: IObjectCollection = unsafe {
        CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("Object collection: {e}"))?
    };
    for item in items {
        let link = shell_link(exe, item, app_id)?;
        unsafe {
            collection
                .AddObject(&link)
                .map_err(|e| format!("Add jump item: {e}"))?;
        }
    }
    let count = unsafe { collection.GetCount().unwrap_or(0) };
    if count == 0 {
        return Err("Jump list collection was empty.".to_string());
    }
    collection.cast().map_err(|e| format!("Object array: {e}"))
}

fn shell_link(exe: &[u16], item: &JumpItem, app_id: &str) -> Result<IShellLinkW, String> {
    let link: IShellLinkW = unsafe {
        CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("Shell link: {e}"))?
    };
    let args = wide_z(&item.arguments);
    let title = wide_z(&item.title);
    unsafe {
        link.SetPath(PCWSTR(exe.as_ptr()))
            .map_err(|e| format!("Link path: {e}"))?;
        link.SetArguments(PCWSTR(args.as_ptr()))
            .map_err(|e| format!("Link arguments: {e}"))?;
        link.SetDescription(PCWSTR(title.as_ptr()))
            .map_err(|e| format!("Link description: {e}"))?;
        let _ = link.SetIconLocation(PCWSTR(exe.as_ptr()), 0);
        set_link_title(&link, &item.title, app_id).map_err(|e| format!("Link title: {e}"))?;
    }
    Ok(link)
}

fn set_link_title(link: &IShellLinkW, title: &str, app_id: &str) -> windows::core::Result<()> {
    let store: IPropertyStore = link.cast()?;
    set_lpwstr(&store, &PKEY_TITLE, title)?;
    set_lpwstr(&store, &PKEY_APP_ID, app_id)?;
    unsafe { store.Commit() }
}

fn set_lpwstr(store: &IPropertyStore, key: &PROPERTYKEY, value: &str) -> windows::core::Result<()> {
    let mut wide = wide_z(value);
    let bytes = wide.len() * std::mem::size_of::<u16>();
    let mem = unsafe { CoTaskMemAlloc(bytes) };
    if mem.is_null() {
        return Err(windows::core::Error::from_hresult(
            windows::Win32::Foundation::E_OUTOFMEMORY,
        ));
    }
    unsafe {
        std::ptr::copy_nonoverlapping(wide.as_mut_ptr(), mem.cast(), wide.len());
        let mut pv = PROPVARIANT::default();
        let inner = std::ops::DerefMut::deref_mut(&mut pv.Anonymous.Anonymous);
        inner.vt = VT_LPWSTR;
        inner.Anonymous.pwszVal = PWSTR(mem.cast());
        let result = store.SetValue(key, &pv);
        PropVariantClear(&mut pv)?;
        result
    }
}

fn removed_arguments(removed: &IObjectArray) -> Vec<String> {
    let count = unsafe { removed.GetCount().unwrap_or(0) }.min(64);
    let mut out = Vec::new();
    for index in 0..count {
        let Ok(link) = (unsafe { removed.GetAt::<IShellLinkW>(index) }) else {
            continue;
        };
        let mut buf = [0u16; 1024];
        if unsafe { link.GetArguments(&mut buf) }.is_err() {
            continue;
        }
        let text = wide_cstr(&buf);
        if !text.is_empty() {
            out.push(text);
        }
    }
    out
}

fn wide_z(text: &str) -> Vec<u16> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    wide
}

fn wide_cstr(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

const PKEY_TITLE: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9),
    pid: 2,
};

const PKEY_APP_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn pins(n: usize) -> Vec<(String, String)> {
        (0..n)
            .map(|i| (format!("Pin {i}"), format!("C:\\Pin{i}")))
            .collect()
    }
    fn drives(n: usize) -> Vec<(String, String)> {
        (0..n)
            .map(|i| {
                let letter = (b'C' + i as u8) as char;
                (format!("Local Disk ({letter}:)"), format!("{letter}:\\"))
            })
            .collect()
    }
    fn folders(n: usize) -> Vec<(String, String)> {
        (0..n)
            .map(|i| (format!("Folder {i}"), format!("C:\\Folder{i}")))
            .collect()
    }

    #[test]
    fn slot_budget_keeps_categories_separated_and_bounded() {
        let plan = plan_jump_list(&JumpListInput {
            pins: pins(6),
            drives: drives(4),
            folders: folders(4),
            max_slots: 10,
        });
        assert_eq!(plan.pinned.len(), 6);
        assert!(plan.tasks.is_empty());
        assert_eq!(plan.drives.len(), 2);
        assert_eq!(plan.folders.len(), 2);
        assert!(plan.slot_count() <= 10);
        assert!(
            plan.pinned
                .iter()
                .all(|item| item.kind == JumpKind::PinOpen)
        );
        assert!(
            plan.drives
                .iter()
                .all(|item| item.arguments.starts_with("--jump "))
        );
        assert_ne!(plan.pinned[0].title, plan.drives[0].title);
    }

    #[test]
    fn few_pins_leave_room_for_drives_and_folders() {
        let plan = plan_jump_list(&JumpListInput {
            pins: pins(2),
            drives: drives(6),
            folders: folders(3),
            max_slots: 10,
        });
        assert_eq!(
            (
                plan.pinned.len(),
                plan.tasks.len(),
                plan.drives.len(),
                plan.folders.len()
            ),
            (2, 0, 5, 3)
        );
    }

    #[test]
    fn tiny_lists_still_show_one_of_each_kind() {
        let plan = plan_jump_list(&JumpListInput {
            pins: pins(3),
            drives: drives(2),
            folders: folders(2),
            max_slots: 4,
        });
        assert_eq!(
            (
                plan.pinned.len(),
                plan.tasks.len(),
                plan.drives.len(),
                plan.folders.len()
            ),
            (2, 0, 1, 1)
        );
        let tighter = plan_jump_list(&JumpListInput {
            pins: pins(1),
            drives: drives(1),
            folders: folders(1),
            max_slots: 2,
        });
        assert_eq!(
            (
                tighter.pinned.len(),
                tighter.tasks.len(),
                tighter.drives.len(),
                tighter.folders.len()
            ),
            (1, 0, 1, 0)
        );
    }

    #[test]
    fn drive_root_arguments_stay_unquoted_and_spaced_paths_are_quoted() {
        assert_eq!(
            format_jump_arguments(JumpKind::Drive, "C:\\"),
            "--jump C:\\"
        );
        assert_eq!(
            format_jump_arguments(JumpKind::PinOpen, "C:\\My Documents\\"),
            "--jump-pin \"C:\\My Documents\""
        );
        assert_eq!(
            parse_jump_arguments("--jump C:\\"),
            Some((JumpKind::Drive, "C:\\".to_string()))
        );
        assert_eq!(
            parse_jump_arguments("--jump-pin \"C:\\My Documents\""),
            Some((JumpKind::PinOpen, "C:\\My Documents".to_string()))
        );
        assert!(parse_jump_arguments("--jump-pinC:\\Nope").is_none());
        assert!(paths_equal_jump("C:", "c:\\"));
    }

    #[test]
    fn removed_pin_unpins_only_that_pin_without_redundant_unpin_tasks() {
        let pins = vec![
            ("Docs".to_string(), "C:\\Docs".to_string()),
            ("Pics".to_string(), "C:\\Pics".to_string()),
        ];
        let dropped = unpin_paths_from_removed(
            &[
                "--jump-pin C:\\Docs".to_string(),
                "--jump C:\\".to_string(),
                "--unpin-folder C:\\Pics".to_string(),
            ],
            &pins,
        );
        assert_eq!(dropped, vec!["C:\\Docs".to_string()]);
        let plan = plan_jump_list(&JumpListInput {
            pins: pins.clone(),
            drives: drives(1),
            folders: vec![],
            max_slots: 8,
        });
        assert!(plan.tasks.is_empty());
        assert!(!removed_unpin_tasks_need_reset(
            &["--unpin-folder C:\\Pics".to_string()],
            &plan
        ));
    }

    #[test]
    fn filter_removed_destinations_drops_pins_drives_and_folders() {
        let input = JumpListInput {
            pins: vec![
                ("Docs".into(), "C:\\Docs".into()),
                ("Pics".into(), "C:\\Pics".into()),
            ],
            drives: vec![
                ("OS (C:)".into(), "C:\\".into()),
                ("Data (D:)".into(), "D:\\".into()),
            ],
            folders: vec![
                ("Desktop".into(), "C:\\Users\\A\\Desktop".into()),
                ("Downloads".into(), "C:\\Users\\A\\Downloads".into()),
            ],
            max_slots: 12,
        };
        let removed = vec![
            "--jump-pin C:\\Docs".to_string(),
            "--jump D:\\".to_string(),
            "--jump \"C:\\Users\\A\\Desktop\"".to_string(),
        ];
        let (kept, dropped_pins) = filter_removed_destinations(&input, &removed);
        assert_eq!(dropped_pins, vec!["C:\\Docs".to_string()]);
        assert_eq!(kept.pins.len(), 1);
        assert_eq!(kept.pins[0].1, "C:\\Pics");
        assert_eq!(kept.drives.len(), 1);
        assert_eq!(kept.drives[0].1, "C:\\");
        assert_eq!(kept.folders.len(), 1);
        assert_eq!(kept.folders[0].1, "C:\\Users\\A\\Downloads");
    }

    #[test]
    fn duplicate_pins_and_known_folders_collapse() {
        let plan = plan_jump_list(&JumpListInput {
            pins: vec![
                ("Docs".into(), "C:\\Docs\\".into()),
                ("Docs again".into(), "c:\\docs".into()),
            ],
            drives: vec![],
            folders: vec![("Documents".into(), "C:\\Docs".into())],
            max_slots: 8,
        });
        assert_eq!(plan.pinned.len(), 1);
        assert!(plan.folders.is_empty());
        assert!(plan.tasks.is_empty());
    }

    #[test]
    fn titles_are_clipped_to_eighty_characters() {
        let long = "A".repeat(200);
        assert_eq!(clip_title(&long).chars().count(), TITLE_CHARS);
        let plan = plan_jump_list(&JumpListInput {
            pins: vec![(long, "C:\\Long".into())],
            drives: vec![],
            folders: vec![],
            max_slots: 4,
        });
        assert_eq!(plan.pinned[0].title.chars().count(), TITLE_CHARS);
        assert!(plan.tasks.is_empty());
    }

    #[test]
    fn com_commit_uses_a_throwaway_app_id_and_deletes_it() {
        let _com = ComGuard::enter();
        let app_z = wide_z(TEST_APP_USER_MODEL_ID);
        unsafe {
            windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(PCWSTR(
                app_z.as_ptr(),
            ))
            .expect("test app id");
        }
        let _ = clear_test_list();
        let exe = std::env::current_exe().expect("exe");
        let wide = crate::model::location::WidePath::from_os_str(exe.as_os_str()).to_wide_z();
        let input = JumpListInput {
            pins: vec![("Windows".into(), "C:\\Windows".into())],
            drives: vec![("Local Disk (C:)".into(), "C:\\".into())],
            folders: vec![("System".into(), "C:\\Windows\\System32".into())],
            max_slots: 0,
        };
        let plan = plan_jump_list(&JumpListInput {
            max_slots: 10,
            ..input.clone()
        });
        assert_eq!(plan.slot_count(), 3);
        let committed = commit_jump_list_for_app(TEST_APP_USER_MODEL_ID, &wide, &input);
        let clear = clear_test_list();
        committed.expect("jump list commit should succeed via categories or AddUserTasks fallback");
        clear.expect("jump list delete");
    }

    #[test]
    fn fallback_user_tasks_preserves_order_and_titles_when_categories_are_denied() {
        let plan = plan_jump_list(&JumpListInput {
            pins: vec![("Docs".into(), "C:\\Docs".into())],
            drives: vec![("Local Disk (C:)".into(), "C:\\".into())],
            folders: vec![("Downloads".into(), "C:\\Downloads".into())],
            max_slots: 10,
        });
        let tasks = plan.fallback_user_tasks();
        assert_eq!(tasks.len(), 3);
        assert_eq!(tasks[0].title, "Docs");
        assert_eq!(tasks[0].arguments, "--jump-pin C:\\Docs");
        assert_eq!(tasks[1].title, "Local Disk (C:)");
        assert_eq!(tasks[1].arguments, "--jump C:\\");
        assert_eq!(tasks[2].title, "Downloads");
        assert_eq!(tasks[2].arguments, "--jump C:\\Downloads");
    }

    #[test]
    fn shell_link_commits_title_and_app_id_properties() {
        let _com = ComGuard::enter();
        let exe = std::env::current_exe().expect("exe");
        let wide = crate::model::location::WidePath::from_os_str(exe.as_os_str()).to_wide_z();
        let item = JumpItem {
            kind: JumpKind::PinOpen,
            title: "Project Docs".to_string(),
            path: "C:\\Docs".to_string(),
            arguments: "--jump-pin C:\\Docs".to_string(),
        };
        let link = shell_link(&wide, &item, TEST_APP_USER_MODEL_ID).expect("shell link");
        let store: IPropertyStore = link.cast().expect("property store");
        unsafe {
            let mut pv = store.GetValue(&PKEY_TITLE).expect("read PKEY_TITLE");
            let inner = &*pv.Anonymous.Anonymous;
            assert_eq!(inner.vt, VT_LPWSTR);
            let title_read = inner.Anonymous.pwszVal.to_string().expect("title string");
            let _ = PropVariantClear(&mut pv);
            assert_eq!(title_read, "Project Docs");
        }
    }

    fn clear_test_list() -> Result<(), String> {
        let list: ICustomDestinationList = unsafe {
            CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("{e}"))?
        };
        let app_z = wide_z(TEST_APP_USER_MODEL_ID);
        unsafe {
            list.SetAppID(PCWSTR(app_z.as_ptr()))
                .map_err(|e| format!("{e}"))?;
            list.DeleteList(PCWSTR(app_z.as_ptr()))
                .map_err(|e| format!("{e}"))?;
        }
        Ok(())
    }

    struct ComGuard(bool);
    impl ComGuard {
        fn enter() -> Self {
            let ok = unsafe {
                windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
                )
            }
            .is_ok();
            Self(ok)
        }
    }
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe {
                    windows::Win32::System::Com::CoUninitialize();
                }
            }
        }
    }
}
