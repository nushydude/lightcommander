use crate::model::location::WidePath;
use crate::model::sort::natural_cmp_u16;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{ERROR_NO_MORE_FILES, HANDLE, WIN32_ERROR};
use windows::Win32::Storage::FileSystem::{
    FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic, FindExSearchLimitToDirectories,
    FindFirstFileExW, FindNextFileW, WIN32_FIND_DATAW,
};
use windows::core::PCWSTR;

pub const TREE_PAGE_SIZE: usize = 200;
pub const TREE_MAX_MATERIALIZED_NODES: usize = 2_000;

#[derive(Clone, Debug)]
pub struct TreeChildEntry {
    pub name: String,
    pub path: WidePath,
    pub is_reparse_point: bool,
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

    // Collect immediate non-hidden/system directories up to bounded cap, then sort & slice page
    let mut dirs: Vec<(Vec<u16>, bool)> = Vec::new();
    let max_scan = offset + page_limit + 512;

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
        let is_dir = (data.dwFileAttributes & 0x10) != 0;
        let is_prot = (data.dwFileAttributes & 0x06) == 0x06;
        let is_hidden = (data.dwFileAttributes & 0x02) != 0;

        if !is_dot && is_dir && !is_prot && !is_hidden {
            let is_reparse = (data.dwFileAttributes & 0x400) != 0;
            dirs.push((name.to_vec(), is_reparse));
            if dirs.len() >= max_scan {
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

    dirs.sort_unstable_by(|a, b| natural_cmp_u16(&a.0, &b.0));

    let total = dirs.len();
    if offset >= total {
        return Ok((Vec::new(), false));
    }
    let end = (offset + page_limit).min(total);
    let has_more = end < total;
    let out = dirs[offset..end]
        .iter()
        .map(|(u, reparse)| TreeChildEntry {
            name: String::from_utf16_lossy(u),
            path: dir.join_child(u),
            is_reparse_point: *reparse,
        })
        .collect();

    Ok((out, has_more))
}
