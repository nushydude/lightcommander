use crate::fs::enum_dir::classify_win32_error;
use crate::metrics::{qpc_now, ticks_to_us};
use crate::model::entry::{
    EntryRecord, FILE_ATTR_DIRECTORY, StorageLimits, is_entry_visible, is_name_surrogate_reparse,
};
use crate::model::location::WidePath;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, HANDLE, WIN32_ERROR};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic,
    FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, GetFileAttributesW,
    INVALID_FILE_ATTRIBUTES, WIN32_FIND_DATAW,
};
use windows::core::PCWSTR;

const FILE_ATTR_REPARSE_POINT: u32 = FILE_ATTRIBUTE_REPARSE_POINT.0;
const STREAM_BATCH_MAX: usize = 512;
const FLUSH_INTERVAL_US: u64 = 50_000;
const FLUSH_DIRS_INTERVAL: u64 = 256;
const CANCEL_CHECK_INTERVAL: usize = 128;
const RECORD_OVERHEAD_BYTES: usize = std::mem::size_of::<EntryRecord>();

#[derive(Clone, Debug)]
pub struct FsSearchItem {
    pub name: Vec<u16>,
    pub rel_dir: Vec<u16>,
    pub attrs: u32,
    pub reparse_tag: u32,
    pub size: u64,
    pub modified_ft: u64,
    pub created_ft: u64,
    pub accessed_ft: u64,
}

#[derive(Clone, Debug)]
pub struct FsSearchBatch {
    pub items: Vec<FsSearchItem>,
    /// Cumulative number of directories scanned so far.
    pub dirs_scanned: u64,
}

#[derive(Clone, Debug)]
pub struct FsSearchSummary {
    #[allow(dead_code)]
    pub matched: usize,
    pub dirs_scanned: u64,
    pub truncated: bool,
    pub access_denied_dirs: u64,
}

struct FindHandleGuard(HANDLE);
impl Drop for FindHandleGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = FindClose(self.0);
        }
    }
}

/// Iteratively (BFS) search `root` and all visible, non-name-surrogate subdirectories.
///
/// Cloud placeholder directories (`IO_REPARSE_TAG_CLOUD*`, e.g. OneDrive) are descended into,
/// while symlinks/junctions/mount points (`IsReparseTagNameSurrogate`) are NEVER followed.
/// Matches are streamed to `on_batch` in chunks so early results surface quickly.
/// Returning `false` from `on_batch` or setting `cancel` stops the walk cleanly.
pub fn search_dir_recursive<M, F>(
    root: &WidePath,
    matches_entry: M,
    show_hidden: bool,
    show_protected_system: bool,
    limits: StorageLimits,
    cancel: &AtomicBool,
    mut on_batch: F,
) -> Result<FsSearchSummary, String>
where
    M: Fn(&[u16], bool, u64) -> bool,
    F: FnMut(FsSearchBatch) -> bool,
{
    if cancel.load(Ordering::Relaxed) {
        return Ok(FsSearchSummary {
            matched: 0,
            dirs_scanned: 0,
            truncated: false,
            access_denied_dirs: 0,
        });
    }

    if root.as_slice().is_empty() {
        return Err("Search root path is empty.".to_string());
    }

    // Precompute `\\?\<root>\` prefix (without trailing NUL) once for all subdirectories.
    let mut root_prefix = root.to_extended_wide_z();
    root_prefix.pop(); // remove trailing NUL
    if root_prefix.last() != Some(&(b'\\' as u16)) {
        root_prefix.push(b'\\' as u16);
    }

    let mut queue: VecDeque<Vec<u16>> = VecDeque::new();
    queue.push_back(Vec::new());

    let mut pattern_buf: Vec<u16> = Vec::with_capacity(root_prefix.len() + 64);
    let mut batch: Vec<FsSearchItem> = Vec::with_capacity(STREAM_BATCH_MAX);
    let mut matched = 0usize;
    let mut used_bytes = 0usize;
    let mut dirs_scanned = 0u64;
    let mut access_denied_dirs = 0u64;
    let mut dirs_since_flush = 0u64;
    let mut last_flush_qpc = qpc_now();
    let mut stopped_by_consumer = false;

    while let Some(rel_dir) = queue.pop_front() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(FsSearchSummary {
                matched,
                dirs_scanned,
                truncated: false,
                access_denied_dirs,
            });
        }

        let is_root = rel_dir.is_empty();
        build_search_pattern(&root_prefix, &rel_dir, &mut pattern_buf);

        let mut data = WIN32_FIND_DATAW::default();
        let handle_res = unsafe {
            FindFirstFileExW(
                PCWSTR(pattern_buf.as_ptr()),
                FindExInfoBasic,
                &mut data as *mut _ as *mut _,
                FindExSearchNameMatch,
                None,
                FIND_FIRST_EX_LARGE_FETCH,
            )
        };

        let handle = match handle_res {
            Ok(h) => FindHandleGuard(h),
            Err(err) => {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(FsSearchSummary {
                        matched,
                        dirs_scanned,
                        truncated: false,
                        access_denied_dirs,
                    });
                }
                let code = extract_win32_error(&err);
                if code == ERROR_FILE_NOT_FOUND {
                    let exists_as_dir = if is_root {
                        is_existing_dir_z(&root.to_extended_wide_z())
                    } else {
                        // Reuse pattern_buf to hold `\\?\<root>\<rel_dir>\0`
                        build_dir_path_z(&root_prefix, &rel_dir, &mut pattern_buf);
                        is_existing_dir_z(&pattern_buf)
                    };
                    if exists_as_dir {
                        dirs_scanned += 1;
                        dirs_since_flush += 1;
                        continue;
                    }
                }
                if is_root {
                    let (_kind, title, detail) = classify_win32_error(code, &err.message());
                    return Err(if detail.is_empty() { title } else { detail });
                }
                access_denied_dirs += 1;
                continue;
            }
        };

        dirs_scanned += 1;
        dirs_since_flush += 1;

        let mut entries_in_dir = 0usize;
        loop {
            entries_in_dir += 1;
            if entries_in_dir.is_multiple_of(CANCEL_CHECK_INTERVAL) {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(FsSearchSummary {
                        matched,
                        dirs_scanned,
                        truncated: false,
                        access_denied_dirs,
                    });
                }
                if !batch.is_empty()
                    && ticks_to_us(qpc_now().saturating_sub(last_flush_qpc)) >= FLUSH_INTERVAL_US
                {
                    let items = std::mem::replace(&mut batch, Vec::with_capacity(STREAM_BATCH_MAX));
                    last_flush_qpc = qpc_now();
                    dirs_since_flush = 0;
                    if !on_batch(FsSearchBatch {
                        items,
                        dirs_scanned,
                    }) {
                        stopped_by_consumer = true;
                        break;
                    }
                }
            }

            let name_u16 = extract_c_file_name(&data.cFileName);
            if !is_dot_entry(name_u16) {
                let attrs = data.dwFileAttributes;

                if is_entry_visible(attrs, show_hidden, show_protected_system) {
                    let is_dir = (attrs & FILE_ATTR_DIRECTORY) != 0;
                    let is_reparse = (attrs & FILE_ATTR_REPARSE_POINT) != 0;
                    let reparse_tag = if is_reparse { data.dwReserved0 } else { 0 };
                    let is_name_surrogate = is_reparse && is_name_surrogate_reparse(reparse_tag);
                    let size = if is_dir {
                        0
                    } else {
                        ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64)
                    };

                    if matches_entry(name_u16, is_dir, size) {
                        let item_bytes = name_u16
                            .len()
                            .saturating_mul(2)
                            .saturating_add(rel_dir.len().saturating_mul(2))
                            .saturating_add(RECORD_OVERHEAD_BYTES);

                        if matched >= limits.max_entries
                            || used_bytes.saturating_add(item_bytes) > limits.max_bytes
                        {
                            if !batch.is_empty() {
                                let items = std::mem::take(&mut batch);
                                let _ = on_batch(FsSearchBatch {
                                    items,
                                    dirs_scanned,
                                });
                            }
                            return Ok(FsSearchSummary {
                                matched,
                                dirs_scanned,
                                truncated: true,
                                access_denied_dirs,
                            });
                        }

                        let modified_ft = ((data.ftLastWriteTime.dwHighDateTime as u64) << 32)
                            | (data.ftLastWriteTime.dwLowDateTime as u64);
                        let created_ft = ((data.ftCreationTime.dwHighDateTime as u64) << 32)
                            | (data.ftCreationTime.dwLowDateTime as u64);
                        let accessed_ft = ((data.ftLastAccessTime.dwHighDateTime as u64) << 32)
                            | (data.ftLastAccessTime.dwLowDateTime as u64);

                        batch.push(FsSearchItem {
                            name: name_u16.to_vec(),
                            rel_dir: rel_dir.clone(),
                            attrs,
                            reparse_tag,
                            size,
                            modified_ft,
                            created_ft,
                            accessed_ft,
                        });
                        matched += 1;
                        used_bytes = used_bytes.saturating_add(item_bytes);

                        if batch.len() >= STREAM_BATCH_MAX {
                            let items =
                                std::mem::replace(&mut batch, Vec::with_capacity(STREAM_BATCH_MAX));
                            last_flush_qpc = qpc_now();
                            dirs_since_flush = 0;
                            if !on_batch(FsSearchBatch {
                                items,
                                dirs_scanned,
                            }) {
                                stopped_by_consumer = true;
                                break;
                            }
                        }
                    }

                    // NEVER descend into name-surrogate reparse points (symlinks/junctions/mounts),
                    // but DO descend into non-surrogate cloud placeholder dirs (e.g. OneDrive).
                    if is_dir && !is_name_surrogate {
                        let child_rel = if rel_dir.is_empty() {
                            name_u16.to_vec()
                        } else {
                            let mut child = Vec::with_capacity(rel_dir.len() + 1 + name_u16.len());
                            child.extend_from_slice(&rel_dir);
                            child.push(b'\\' as u16);
                            child.extend_from_slice(name_u16);
                            child
                        };
                        queue.push_back(child_rel);
                    }
                }
            }

            let next_res = unsafe { FindNextFileW(handle.0, &mut data) };
            if let Err(err) = next_res {
                let code = extract_win32_error(&err);
                if code == ERROR_NO_MORE_FILES {
                    break;
                }
                if cancel.load(Ordering::Relaxed) {
                    return Ok(FsSearchSummary {
                        matched,
                        dirs_scanned,
                        truncated: false,
                        access_denied_dirs,
                    });
                }
                if is_root {
                    let (_kind, title, detail) = classify_win32_error(code, &err.message());
                    return Err(if detail.is_empty() { title } else { detail });
                }
                access_denied_dirs += 1;
                break;
            }
        }

        if stopped_by_consumer {
            return Ok(FsSearchSummary {
                matched,
                dirs_scanned,
                truncated: false,
                access_denied_dirs,
            });
        }

        if !batch.is_empty()
            && (dirs_since_flush >= FLUSH_DIRS_INTERVAL
                || ticks_to_us(qpc_now().saturating_sub(last_flush_qpc)) >= FLUSH_INTERVAL_US)
        {
            if cancel.load(Ordering::Relaxed) {
                return Ok(FsSearchSummary {
                    matched,
                    dirs_scanned,
                    truncated: false,
                    access_denied_dirs,
                });
            }
            let items = std::mem::replace(&mut batch, Vec::with_capacity(STREAM_BATCH_MAX));
            last_flush_qpc = qpc_now();
            dirs_since_flush = 0;
            if !on_batch(FsSearchBatch {
                items,
                dirs_scanned,
            }) {
                return Ok(FsSearchSummary {
                    matched,
                    dirs_scanned,
                    truncated: false,
                    access_denied_dirs,
                });
            }
        }
    }

    if !batch.is_empty() && !cancel.load(Ordering::Relaxed) {
        let _ = on_batch(FsSearchBatch {
            items: batch,
            dirs_scanned,
        });
    }

    Ok(FsSearchSummary {
        matched,
        dirs_scanned,
        truncated: false,
        access_denied_dirs,
    })
}

fn build_search_pattern(root_prefix: &[u16], rel_dir: &[u16], out: &mut Vec<u16>) {
    out.clear();
    out.extend_from_slice(root_prefix);
    if !rel_dir.is_empty() {
        out.extend_from_slice(rel_dir);
        out.push(b'\\' as u16);
    }
    out.push(b'*' as u16);
    out.push(0);
}

fn build_dir_path_z(root_prefix: &[u16], rel_dir: &[u16], out: &mut Vec<u16>) {
    out.clear();
    out.extend_from_slice(root_prefix);
    out.extend_from_slice(rel_dir);
    out.push(0);
}

fn is_existing_dir_z(path_z: &[u16]) -> bool {
    let attrs = unsafe { GetFileAttributesW(PCWSTR(path_z.as_ptr())) };
    attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTR_DIRECTORY) != 0
}

#[inline]
fn extract_c_file_name(buf: &[u16; 260]) -> &[u16] {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    &buf[..len]
}

#[inline]
fn is_dot_entry(name: &[u16]) -> bool {
    (name.len() == 1 && name[0] == b'.' as u16)
        || (name.len() == 2 && name[0] == b'.' as u16 && name[1] == b'.' as u16)
}

#[inline]
fn extract_win32_error(err: &windows::core::Error) -> WIN32_ERROR {
    WIN32_ERROR::from_error(err).unwrap_or_else(|| {
        let raw = err.code().0 as u32;
        if (raw >> 16) == 0x8007 {
            WIN32_ERROR(raw & 0xFFFF)
        } else {
            WIN32_ERROR(raw)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::entry::DEFAULT_MAX_STORAGE_BYTES;
    use crate::model::entry::{FILE_ATTR_HIDDEN, FILE_ATTR_SYSTEM};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicUsize;
    use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW};

    static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct TempTree {
        root: PathBuf,
        junctions: Vec<PathBuf>,
    }

    impl TempTree {
        fn new(label: &str) -> Self {
            let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "lc-search-test-{}-{}-{}-{}",
                label,
                std::process::id(),
                seq,
                qpc_now()
            ));
            std::fs::create_dir_all(&root).unwrap();
            Self {
                root,
                junctions: Vec::new(),
            }
        }

        fn path(&self) -> &Path {
            &self.root
        }

        fn wide_path(&self) -> WidePath {
            WidePath::from_os_str(self.root.as_os_str())
        }

        fn add_junction(&mut self, link_path: PathBuf) {
            self.junctions.push(link_path);
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            for j in &self.junctions {
                let _ = std::fs::remove_dir(j);
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn set_attrs(path: &Path, attrs: u32) {
        let wp = WidePath::from_os_str(path.as_os_str());
        let z = wp.to_extended_wide_z();
        unsafe {
            SetFileAttributesW(PCWSTR(z.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(attrs)).unwrap();
        }
    }

    fn item_name(item: &FsSearchItem) -> String {
        String::from_utf16_lossy(&item.name)
    }

    fn item_rel_dir(item: &FsSearchItem) -> String {
        String::from_utf16_lossy(&item.rel_dir)
    }

    #[test]
    fn nested_subfolders_populate_rel_dir_and_zero_dir_size() {
        let tree = TempTree::new("nested");
        std::fs::create_dir_all(tree.path().join("sub").join("deep")).unwrap();
        std::fs::write(tree.path().join("root_file.txt"), b"hello").unwrap();
        std::fs::write(tree.path().join("sub").join("mid.txt"), b"1234567").unwrap();
        std::fs::write(
            tree.path().join("sub").join("deep").join("leaf.txt"),
            b"abc",
        )
        .unwrap();

        let cancel = AtomicBool::new(false);
        let mut items = Vec::new();
        let mut last_batch_dirs = 0u64;
        let summary = search_dir_recursive(
            &tree.wide_path(),
            |_, _, _| true,
            false,
            false,
            StorageLimits::default(),
            &cancel,
            |batch| {
                assert!(batch.dirs_scanned >= last_batch_dirs);
                last_batch_dirs = batch.dirs_scanned;
                items.extend(batch.items);
                true
            },
        )
        .unwrap();

        assert!(!summary.truncated);
        assert_eq!(summary.access_denied_dirs, 0);
        assert_eq!(summary.dirs_scanned, 3);
        assert_eq!(last_batch_dirs, 3);
        assert_eq!(summary.matched, 5);
        assert_eq!(items.len(), 5);

        let by_name = |target: &str| {
            items
                .iter()
                .find(|i| item_name(i) == target)
                .unwrap_or_else(|| panic!("missing {target}"))
        };

        let rf = by_name("root_file.txt");
        assert_eq!(item_rel_dir(rf), "");
        assert_eq!(rf.size, 5);
        assert!(rf.modified_ft > 0);

        let sub = by_name("sub");
        assert_eq!(item_rel_dir(sub), "");
        assert_eq!(sub.size, 0);
        assert_ne!(sub.attrs & FILE_ATTR_DIRECTORY, 0);

        let mid = by_name("mid.txt");
        assert_eq!(item_rel_dir(mid), "sub");
        assert_eq!(mid.size, 7);

        let deep = by_name("deep");
        assert_eq!(item_rel_dir(deep), "sub");
        assert_eq!(deep.size, 0);

        let leaf = by_name("leaf.txt");
        assert_eq!(item_rel_dir(leaf), r"sub\deep");
        assert_eq!(leaf.size, 3);

        // Verify BFS ordering: shallower entries appear before deeper ones
        let idx_root = items
            .iter()
            .position(|i| item_name(i) == "root_file.txt")
            .unwrap();
        let idx_mid = items
            .iter()
            .position(|i| item_name(i) == "mid.txt")
            .unwrap();
        let idx_leaf = items
            .iter()
            .position(|i| item_name(i) == "leaf.txt")
            .unwrap();
        assert!(idx_root < idx_mid);
        assert!(idx_mid < idx_leaf);
    }

    #[test]
    fn hidden_and_protected_system_visibility_rules() {
        let tree = TempTree::new("hidden");
        let vis_file = tree.path().join("visible.txt");
        let hid_file = tree.path().join("secret.txt");
        let sys_file = tree.path().join("os_protected.sys");
        let hid_dir = tree.path().join("hidden_dir");
        let inside_hid = hid_dir.join("nested_in_hidden.txt");
        let sys_dir = tree.path().join("system_dir");
        let inside_sys = sys_dir.join("nested_in_sys.txt");

        std::fs::write(&vis_file, b"v").unwrap();
        std::fs::write(&hid_file, b"h").unwrap();
        std::fs::write(&sys_file, b"s").unwrap();
        std::fs::create_dir_all(&hid_dir).unwrap();
        std::fs::write(&inside_hid, b"ih").unwrap();
        std::fs::create_dir_all(&sys_dir).unwrap();
        std::fs::write(&inside_sys, b"is").unwrap();

        set_attrs(&hid_file, FILE_ATTR_HIDDEN);
        set_attrs(&sys_file, FILE_ATTR_HIDDEN | FILE_ATTR_SYSTEM);
        set_attrs(&hid_dir, FILE_ATTR_DIRECTORY | FILE_ATTR_HIDDEN);
        set_attrs(
            &sys_dir,
            FILE_ATTR_DIRECTORY | FILE_ATTR_HIDDEN | FILE_ATTR_SYSTEM,
        );

        let cancel = AtomicBool::new(false);

        // show_hidden = false, show_protected_system = false: only visible.txt
        let mut names_no_hidden = Vec::new();
        let sum_no_hidden = search_dir_recursive(
            &tree.wide_path(),
            |_, _, _| true,
            false,
            false,
            StorageLimits::default(),
            &cancel,
            |b| {
                names_no_hidden.extend(b.items.iter().map(item_name));
                true
            },
        )
        .unwrap();
        assert_eq!(names_no_hidden, vec!["visible.txt"]);
        assert_eq!(sum_no_hidden.dirs_scanned, 1);

        // show_hidden = true, show_protected_system = false:
        // visible.txt, secret.txt, hidden_dir, nested_in_hidden.txt
        let mut names_with_hidden = Vec::new();
        let sum_with_hidden = search_dir_recursive(
            &tree.wide_path(),
            |_, _, _| true,
            true,
            false,
            StorageLimits::default(),
            &cancel,
            |b| {
                names_with_hidden.extend(b.items.iter().map(item_name));
                true
            },
        )
        .unwrap();
        names_with_hidden.sort();
        assert_eq!(
            names_with_hidden,
            vec![
                "hidden_dir",
                "nested_in_hidden.txt",
                "secret.txt",
                "visible.txt",
            ]
        );
        assert_eq!(sum_with_hidden.dirs_scanned, 2);

        // show_hidden = true, show_protected_system = true: also includes protected system entries
        let mut names_with_sys = Vec::new();
        let sum_with_sys = search_dir_recursive(
            &tree.wide_path(),
            |_, _, _| true,
            true,
            true,
            StorageLimits::default(),
            &cancel,
            |b| {
                names_with_sys.extend(b.items.iter().map(item_name));
                true
            },
        )
        .unwrap();
        names_with_sys.sort();
        assert_eq!(
            names_with_sys,
            vec![
                "hidden_dir",
                "nested_in_hidden.txt",
                "nested_in_sys.txt",
                "os_protected.sys",
                "secret.txt",
                "system_dir",
                "visible.txt",
            ]
        );
        assert_eq!(sum_with_sys.dirs_scanned, 3);
    }

    #[test]
    fn cancellation_stops_pre_and_mid_search() {
        let tree = TempTree::new("cancel");
        for i in 0..20 {
            let sub = tree.path().join(format!("dir_{i:02}"));
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(sub.join("file.txt"), b"x").unwrap();
        }

        // Pre-cancelled emits nothing and scans 0 dirs
        let pre_cancel = AtomicBool::new(true);
        let mut pre_items = 0usize;
        let pre_sum = search_dir_recursive(
            &tree.wide_path(),
            |_, _, _| true,
            false,
            false,
            StorageLimits::default(),
            &pre_cancel,
            |b| {
                pre_items += b.items.len();
                true
            },
        )
        .unwrap();
        assert_eq!(pre_items, 0);
        assert_eq!(pre_sum.matched, 0);
        assert_eq!(pre_sum.dirs_scanned, 0);
        assert!(!pre_sum.truncated);

        // Mid-search cancellation via AtomicBool triggered during predicate
        let mid_cancel = AtomicBool::new(false);
        let seen = AtomicUsize::new(0);
        let mid_sum = search_dir_recursive(
            &tree.wide_path(),
            |_, _, _| {
                if seen.fetch_add(1, Ordering::Relaxed) >= 5 {
                    mid_cancel.store(true, Ordering::Relaxed);
                }
                true
            },
            false,
            false,
            StorageLimits::default(),
            &mid_cancel,
            |_| true,
        )
        .unwrap();
        assert!(mid_sum.dirs_scanned < 21);
        assert!(!mid_sum.truncated);
    }

    #[test]
    fn storage_limits_enforce_max_entries_and_max_bytes() {
        let tree = TempTree::new("limits");
        for i in 0..12 {
            std::fs::write(tree.path().join(format!("item_{i:02}.txt")), b"data").unwrap();
        }

        let cancel = AtomicBool::new(false);
        let mut collected = Vec::new();
        let limits = StorageLimits {
            max_entries: 5,
            max_bytes: DEFAULT_MAX_STORAGE_BYTES,
        };
        let summary = search_dir_recursive(
            &tree.wide_path(),
            |_, _, _| true,
            false,
            false,
            limits,
            &cancel,
            |b| {
                collected.extend(b.items);
                true
            },
        )
        .unwrap();
        assert!(summary.truncated);
        assert_eq!(summary.matched, 5);
        assert_eq!(collected.len(), 5);

        // Tiny byte budget allows only a few items
        let mut byte_collected = Vec::new();
        let byte_limits = StorageLimits {
            max_entries: 1000,
            max_bytes: 120,
        };
        let byte_sum = search_dir_recursive(
            &tree.wide_path(),
            |_, _, _| true,
            false,
            false,
            byte_limits,
            &cancel,
            |b| {
                byte_collected.extend(b.items);
                true
            },
        )
        .unwrap();
        assert!(byte_sum.truncated);
        assert!(byte_sum.matched < 12);
        assert_eq!(byte_collected.len(), byte_sum.matched);
    }

    #[test]
    fn predicate_filters_files_and_folders_while_descending_unmatched_dirs() {
        let tree = TempTree::new("predicate");
        let a = tree.path().join("alpha");
        let b = a.join("report_dir");
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(tree.path().join("notes.txt"), b"n").unwrap();
        std::fs::write(a.join("report_q1.pdf"), b"q1").unwrap();
        std::fs::write(b.join("report_q2.pdf"), b"q2").unwrap();
        std::fs::write(b.join("other.txt"), b"o").unwrap();

        let cancel = AtomicBool::new(false);
        let mut matches = Vec::new();
        let summary = search_dir_recursive(
            &tree.wide_path(),
            |name, _, _| {
                String::from_utf16_lossy(name)
                    .to_ascii_lowercase()
                    .contains("report")
            },
            false,
            false,
            StorageLimits::default(),
            &cancel,
            |batch| {
                matches.extend(batch.items);
                true
            },
        )
        .unwrap();

        assert_eq!(summary.matched, 3);
        assert_eq!(summary.dirs_scanned, 3);
        let mut pairs: Vec<(String, String, bool)> = matches
            .iter()
            .map(|i| {
                (
                    item_rel_dir(i),
                    item_name(i),
                    (i.attrs & FILE_ATTR_DIRECTORY) != 0,
                )
            })
            .collect();
        pairs.sort();
        assert_eq!(
            pairs,
            vec![
                ("alpha".to_string(), "report_dir".to_string(), true),
                ("alpha".to_string(), "report_q1.pdf".to_string(), false),
                (
                    r"alpha\report_dir".to_string(),
                    "report_q2.pdf".to_string(),
                    false
                ),
            ]
        );
    }

    #[test]
    fn directory_junction_is_never_followed() {
        let mut tree = TempTree::new("junction");
        let real_sub = tree.path().join("real");
        std::fs::create_dir_all(&real_sub).unwrap();
        std::fs::write(real_sub.join("target.txt"), b"ok").unwrap();

        // Create a cyclic directory junction inside `real` pointing back to root
        let junction = real_sub.join("loop_back");
        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction.to_string_lossy(),
                &tree.path().to_string_lossy(),
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        let Ok(st) = status else {
            return;
        };
        if !st.success() {
            return;
        }
        tree.add_junction(junction);

        let cancel = AtomicBool::new(false);
        let mut items = Vec::new();
        let summary = search_dir_recursive(
            &tree.wide_path(),
            |_, _, _| true,
            false,
            false,
            StorageLimits::default(),
            &cancel,
            |b| {
                items.extend(b.items);
                true
            },
        )
        .unwrap();

        assert!(!summary.truncated);
        // Only root and `real` should be scanned; `loop_back` junction must NOT be descended into.
        assert_eq!(summary.dirs_scanned, 2);
        let loop_item = items
            .iter()
            .find(|i| item_name(i) == "loop_back")
            .expect("junction itself should be matched");
        assert_ne!(loop_item.attrs & FILE_ATTR_REPARSE_POINT, 0);
        assert_ne!(loop_item.reparse_tag, 0);
        assert_eq!(loop_item.size, 0);
    }

    #[test]
    fn nonexistent_root_returns_error() {
        let missing = WidePath::from_os_str(
            std::env::temp_dir()
                .join(format!(
                    "lc-nonexistent-{}-{}",
                    std::process::id(),
                    qpc_now()
                ))
                .as_os_str(),
        );
        let cancel = AtomicBool::new(false);
        let res = search_dir_recursive(
            &missing,
            |_, _, _| true,
            false,
            false,
            StorageLimits::default(),
            &cancel,
            |_| true,
        );
        assert!(res.is_err());
    }
}
