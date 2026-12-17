use crate::metrics::{qpc_now, ticks_to_us};
use crate::model::entry::{EntryRecord, RawBatch, compute_ext_offset};
use crate::model::location::WidePath;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_BAD_NETPATH, ERROR_FILE_NOT_FOUND, ERROR_NETWORK_UNREACHABLE,
    ERROR_NO_MORE_FILES, ERROR_NOT_READY, ERROR_PATH_NOT_FOUND, HANDLE, WIN32_ERROR,
};
use windows::Win32::Storage::FileSystem::{
    FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW,
    FindNextFileW, GetFileAttributesW, INVALID_FILE_ATTRIBUTES, WIN32_FIND_DATAW,
};
use windows::core::PCWSTR;

const FIRST_BATCH_MAX: usize = 64;
const FIRST_BATCH_US: u64 = 8_000;
const STREAM_BATCH_MAX: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureKind {
    AccessDenied,
    NotFound,
    Unavailable,
    Other,
}

#[derive(Clone, Debug)]
pub enum ReadEvent {
    Batch {
        tab_id: u64,
        nav_gen: u64,
        batch: RawBatch,
    },
    End {
        tab_id: u64,
        nav_gen: u64,
        total_raw: usize,
    },
    Failure {
        tab_id: u64,
        nav_gen: u64,
        title: String,
        detail: String,
    },
}

struct FindHandleGuard(HANDLE);
impl Drop for FindHandleGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = FindClose(self.0);
        }
    }
}

pub fn enumerate_directory_with_sink(
    tab_id: u64,
    nav_gen: u64,
    dir: &WidePath,
    cancel: &Arc<AtomicBool>,
    emit: &mut dyn FnMut(ReadEvent) -> bool,
) {
    if cancel.load(Ordering::Acquire) {
        return;
    }

    // Build `\\?\<dir>\*` search pattern
    let mut pattern = dir.to_extended_wide_z();
    pattern.pop(); // remove trailing NUL
    if pattern.last() != Some(&(b'\\' as u16)) {
        pattern.push(b'\\' as u16);
    }
    pattern.push(b'*' as u16);
    pattern.push(0);

    let mut data = WIN32_FIND_DATAW::default();
    let handle_res = unsafe {
        FindFirstFileExW(
            PCWSTR(pattern.as_ptr()),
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
            if cancel.load(Ordering::Acquire) {
                return;
            }
            let code = extract_win32_error(&err);
            if code == ERROR_FILE_NOT_FOUND {
                // Distinguish empty drive root from missing directory
                let dir_z = dir.to_extended_wide_z();
                let attrs = unsafe { GetFileAttributesW(PCWSTR(dir_z.as_ptr())) };
                if attrs != INVALID_FILE_ATTRIBUTES && (attrs & 0x10) != 0 {
                    let _ = emit(ReadEvent::End {
                        tab_id,
                        nav_gen,
                        total_raw: 0,
                    });
                    return;
                }
            }
            let (_kind, title, detail) = classify_win32_error(code, &err.message());
            let _ = emit(ReadEvent::Failure {
                tab_id,
                nav_gen,
                title,
                detail,
            });
            return;
        }
    };

    let mut total_raw = 0usize;
    let mut first_batch = true;
    let mut batch_limit = FIRST_BATCH_MAX;
    let mut batch = RawBatch {
        name_arena: Vec::with_capacity(FIRST_BATCH_MAX * 24),
        entries: Vec::with_capacity(FIRST_BATCH_MAX),
        created_ft: Vec::with_capacity(FIRST_BATCH_MAX),
        accessed_ft: Vec::with_capacity(FIRST_BATCH_MAX),
        recycle_meta: None,
    };
    let mut first_entry_qpc: Option<u64> = None;

    loop {
        if cancel.load(Ordering::Acquire) {
            return;
        }

        let name_u16 = extract_c_file_name(&data.cFileName);
        if !is_dot_entry(name_u16) {
            if first_entry_qpc.is_none() {
                first_entry_qpc = Some(qpc_now());
            }
            let is_dir = (data.dwFileAttributes & 0x10) != 0;
            let reparse_tag = if (data.dwFileAttributes & 0x400) != 0 {
                data.dwReserved0
            } else {
                0
            };
            let size = if is_dir {
                0
            } else {
                ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64)
            };
            let modified_ft = ((data.ftLastWriteTime.dwHighDateTime as u64) << 32)
                | (data.ftLastWriteTime.dwLowDateTime as u64);
            let created_ft = ((data.ftCreationTime.dwHighDateTime as u64) << 32)
                | (data.ftCreationTime.dwLowDateTime as u64);
            let accessed_ft = ((data.ftLastAccessTime.dwHighDateTime as u64) << 32)
                | (data.ftLastAccessTime.dwLowDateTime as u64);

            if let (Ok(off), Ok(len)) = (
                u32::try_from(batch.name_arena.len()),
                u16::try_from(name_u16.len()),
            ) {
                batch.name_arena.extend_from_slice(name_u16);
                batch.entries.push(EntryRecord {
                    name_offset: off,
                    name_len: len,
                    ext_offset: compute_ext_offset(name_u16, is_dir),
                    attrs: data.dwFileAttributes,
                    reparse_tag,
                    size,
                    modified_ft,
                });
                batch.created_ft.push(created_ft);
                batch.accessed_ft.push(accessed_ft);
                total_raw += 1;
            }

            let time_flush = first_batch
                && first_entry_qpc
                    .is_some_and(|t0| ticks_to_us(qpc_now().saturating_sub(t0)) >= FIRST_BATCH_US);
            if batch.entries.len() >= batch_limit || time_flush {
                let to_send = std::mem::replace(
                    &mut batch,
                    RawBatch {
                        name_arena: Vec::with_capacity(STREAM_BATCH_MAX * 24),
                        entries: Vec::with_capacity(STREAM_BATCH_MAX),
                        created_ft: Vec::with_capacity(STREAM_BATCH_MAX),
                        accessed_ft: Vec::with_capacity(STREAM_BATCH_MAX),
                        recycle_meta: None,
                    },
                );
                if cancel.load(Ordering::Acquire)
                    || !emit(ReadEvent::Batch {
                        tab_id,
                        nav_gen,
                        batch: to_send,
                    })
                {
                    return;
                }
                first_batch = false;
                batch_limit = STREAM_BATCH_MAX;
            }
        }

        let next_res = unsafe { FindNextFileW(handle.0, &mut data) };
        if let Err(err) = next_res {
            let code = extract_win32_error(&err);
            if code == ERROR_NO_MORE_FILES {
                break;
            }
            if cancel.load(Ordering::Acquire) {
                return;
            }
            if !batch.entries.is_empty()
                && !emit(ReadEvent::Batch {
                    tab_id,
                    nav_gen,
                    batch,
                })
            {
                return;
            }
            let (_kind, title, detail) = classify_win32_error(code, &err.message());
            let _ = emit(ReadEvent::Failure {
                tab_id,
                nav_gen,
                title,
                detail,
            });
            return;
        }
    }

    if cancel.load(Ordering::Acquire) {
        return;
    }

    if !batch.entries.is_empty()
        && !emit(ReadEvent::Batch {
            tab_id,
            nav_gen,
            batch,
        })
    {
        return;
    }

    let _ = emit(ReadEvent::End {
        tab_id,
        nav_gen,
        total_raw,
    });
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

pub fn classify_win32_error(
    code: WIN32_ERROR,
    fallback_msg: &str,
) -> (FailureKind, String, String) {
    match code {
        c if c == ERROR_ACCESS_DENIED => (
            FailureKind::AccessDenied,
            "Access denied".to_string(),
            "You do not have permission to view this folder.".to_string(),
        ),
        c if c == ERROR_FILE_NOT_FOUND || c == ERROR_PATH_NOT_FOUND => (
            FailureKind::NotFound,
            "Folder not found".to_string(),
            "The folder could not be found. It may have been moved or deleted.".to_string(),
        ),
        c if c == ERROR_NOT_READY || c == ERROR_BAD_NETPATH || c == ERROR_NETWORK_UNREACHABLE => (
            FailureKind::Unavailable,
            "Location unavailable".to_string(),
            "This drive or network location is currently unreachable.".to_string(),
        ),
        _ => (
            FailureKind::Other,
            "Unable to open folder".to_string(),
            if fallback_msg.is_empty() {
                format!("Windows error 0x{:08X}.", code.0)
            } else {
                fallback_msg.to_string()
            },
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pre_cancelled_enumeration_emits_nothing() {
        let cancel = Arc::new(AtomicBool::new(true));
        let dir = WidePath::from_str_lossless(r"C:\Windows");
        let mut count = 0usize;
        enumerate_directory_with_sink(1, 1, &dir, &cancel, &mut |_| {
            count += 1;
            true
        });
        assert_eq!(count, 0);
    }

    #[test]
    fn enumerates_temp_directory_without_error_no_more_files_failure() {
        let root = std::env::temp_dir().join(format!(
            "lc-enum-test-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        std::fs::create_dir_all(root.join("sub_folder")).unwrap();
        std::fs::write(root.join("a.txt"), b"hello").unwrap();
        std::fs::write(root.join("b.txt"), b"world").unwrap();
        std::fs::write(root.join("c.log"), b"log").unwrap();

        let cancel = Arc::new(AtomicBool::new(false));
        let wp = WidePath::from_os_str(root.as_os_str());
        let mut total_items = 0usize;
        let mut got_end = None;
        let mut got_failure = false;

        enumerate_directory_with_sink(1, 1, &wp, &cancel, &mut |ev| {
            match ev {
                ReadEvent::Batch { batch, .. } => total_items += batch.entries.len(),
                ReadEvent::End { total_raw, .. } => got_end = Some(total_raw),
                ReadEvent::Failure { .. } => got_failure = true,
            }
            true
        });

        let _ = std::fs::remove_dir_all(&root);
        assert!(!got_failure);
        assert_eq!(total_items, 4);
        assert_eq!(got_end, Some(4));
    }
}
