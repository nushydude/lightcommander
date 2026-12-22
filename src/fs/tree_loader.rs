use crate::model::entry::{
    FILE_ATTR_DIRECTORY, FILE_ATTR_HIDDEN, FILE_ATTR_REPARSE_POINT, is_entry_visible,
    is_name_surrogate_reparse,
};
use crate::model::location::WidePath;
use crate::model::sort::SortKeys;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{ERROR_NO_MORE_FILES, HANDLE, WIN32_ERROR};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM, FIND_FIRST_EX_LARGE_FETCH, FindClose,
    FindExInfoBasic, FindExSearchLimitToDirectories, FindFirstFileExW, FindNextFileW,
    WIN32_FIND_DATAW,
};
use windows::core::PCWSTR;

pub const TREE_PAGE_SIZE: usize = 200;
pub const TREE_MAX_MATERIALIZED_NODES: usize = 2_000;
pub const TREE_MAX_SCAN_DIRS: usize = 50_000;

#[derive(Clone, Debug)]
pub struct TreeChildEntry {
    pub name: String,
    pub path: WidePath,
    /// True only for name-surrogate reparse points (symlinks/junctions/mounts),
    /// NOT cloud placeholder folders (OneDrive Files On-Demand).
    #[allow(dead_code)]
    pub is_reparse_point: bool,
    pub is_name_surrogate: bool,
    #[allow(dead_code)]
    pub reparse_tag: u32,
    pub is_hidden: bool,
    pub has_custom_icon: bool,
}

#[derive(Clone, Debug)]
pub struct TreeChildrenResult {
    pub node_id: u64,
    pub offset: usize,
    pub children: Vec<TreeChildEntry>,
    pub has_more: bool,
    pub next_offset: usize,
}

struct FindGuard(HANDLE);
impl Drop for FindGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = FindClose(self.0);
        }
    }
}

/// Enumerate immediate child directories lazily for tree node expansion (never recurses).
pub fn enumerate_tree_children(
    dir: &WidePath,
    offset: usize,
    page_limit: usize,
    show_hidden: bool,
    show_protected_system: bool,
    cancel: &Arc<AtomicBool>,
) -> Result<(Vec<TreeChildEntry>, bool), String> {
    if cancel.load(Ordering::Acquire) {
        return Ok((Vec::new(), false));
    }

    let mut pattern = dir.to_extended_wide_z();
    pattern.pop();
    if pattern.last() != Some(&(b'\\' as u16)) {
        pattern.push(b'\\' as u16);
    }
    pattern.push(b'*' as u16);
    pattern.push(0);

    let mut data = WIN32_FIND_DATAW::default();
    let handle = match unsafe {
        FindFirstFileExW(
            PCWSTR(pattern.as_ptr()),
            FindExInfoBasic,
            &mut data as *mut _ as *mut _,
            FindExSearchLimitToDirectories,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    } {
        Ok(h) => FindGuard(h),
        Err(e) => return Err(e.message()),
    };

    // Scan up to a generous safety cap BEFORE sorting so alphabetically early folders
    // in large directories (e.g. node_modules) are never dropped prior to pagination.
    let mut dirs: Vec<(Vec<u16>, u32, bool, bool, bool)> = Vec::new();

    loop {
        if cancel.load(Ordering::Acquire) {
            return Ok((Vec::new(), false));
        }
        let len = data
            .cFileName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(data.cFileName.len());
        let name = &data.cFileName[..len];
        let is_dot = (name.len() == 1 && name[0] == b'.' as u16)
            || (name.len() == 2 && name[0] == b'.' as u16 && name[1] == b'.' as u16);
        let attrs = data.dwFileAttributes;
        let is_dir = (attrs & FILE_ATTR_DIRECTORY) != 0;

        if !is_dot && is_dir && is_entry_visible(attrs, show_hidden, show_protected_system) {
            let is_reparse = (attrs & FILE_ATTR_REPARSE_POINT) != 0;
            let reparse_tag = if is_reparse { data.dwReserved0 } else { 0 };
            let is_name_surrogate = is_reparse && is_name_surrogate_reparse(reparse_tag);
            let is_hidden = (attrs & FILE_ATTR_HIDDEN) != 0;
            let has_custom_icon = (attrs
                & (FILE_ATTRIBUTE_READONLY.0 | FILE_ATTRIBUTE_SYSTEM.0 | FILE_ATTR_REPARSE_POINT))
                != 0;
            dirs.push((
                name.to_vec(),
                reparse_tag,
                is_name_surrogate,
                is_hidden,
                has_custom_icon,
            ));
            if dirs.len() >= TREE_MAX_SCAN_DIRS {
                break;
            }
        }

        if let Err(err) = unsafe { FindNextFileW(handle.0, &mut data) } {
            let code = WIN32_ERROR::from_error(&err).unwrap_or(WIN32_ERROR(err.code().0 as u32));
            if code == ERROR_NO_MORE_FILES {
                break;
            }
            break;
        }
    }

    let mut keys = SortKeys::for_user();
    dirs.sort_by_cached_key(|dir| (keys.key(&dir.0).to_vec(), dir.0.clone()));

    let total = dirs.len();
    if offset >= total {
        return Ok((Vec::new(), false));
    }
    let end = (offset + page_limit).min(total);
    let has_more = end < total;
    let out = dirs[offset..end]
        .iter()
        .map(
            |(u, reparse_tag, is_name_surrogate, is_hidden, has_custom_icon)| TreeChildEntry {
                name: String::from_utf16_lossy(u),
                path: dir.join_child(u),
                is_reparse_point: *is_name_surrogate,
                is_name_surrogate: *is_name_surrogate,
                reparse_tag: *reparse_tag,
                is_hidden: *is_hidden,
                has_custom_icon: *has_custom_icon,
            },
        )
        .collect();

    Ok((out, has_more))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::entry::FILE_ATTR_SYSTEM;
    use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW};

    #[test]
    fn tree_loader_respects_hidden_and_protected_system_flags() {
        let root = std::env::temp_dir().join(format!(
            "lc-tree-test-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let vis = root.join("alpha");
        let hid = root.join("hidden_folder");
        let sys = root.join("sys_folder");
        std::fs::create_dir_all(&vis).unwrap();
        std::fs::create_dir_all(&hid).unwrap();
        std::fs::create_dir_all(&sys).unwrap();

        let set_attr = |p: &std::path::Path, a: u32| {
            let wp = WidePath::from_os_str(p.as_os_str()).to_extended_wide_z();
            unsafe {
                SetFileAttributesW(PCWSTR(wp.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(a)).unwrap();
            }
        };
        set_attr(&hid, FILE_ATTR_DIRECTORY | FILE_ATTR_HIDDEN);
        set_attr(
            &sys,
            FILE_ATTR_DIRECTORY | FILE_ATTR_HIDDEN | FILE_ATTR_SYSTEM,
        );

        let wp = WidePath::from_os_str(root.as_os_str());
        let cancel = Arc::new(AtomicBool::new(false));

        let (c0, _) = enumerate_tree_children(&wp, 0, 50, false, false, &cancel).unwrap();
        assert_eq!(c0.len(), 1);
        assert_eq!(c0[0].name, "alpha");
        assert!(!c0[0].is_hidden);

        let (c1, _) = enumerate_tree_children(&wp, 0, 50, true, false, &cancel).unwrap();
        let names1: Vec<&str> = c1.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names1, vec!["alpha", "hidden_folder"]);
        assert!(c1[1].is_hidden);

        let (c2, _) = enumerate_tree_children(&wp, 0, 50, true, true, &cancel).unwrap();
        let names2: Vec<&str> = c2.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names2, vec!["alpha", "hidden_folder", "sys_folder"]);

        let _ = std::fs::remove_dir_all(&root);
    }
}
