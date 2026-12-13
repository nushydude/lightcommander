use crate::model::location::WidePath;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ACTION_RENAMED_NEW_NAME, FILE_ACTION_RENAMED_OLD_NAME,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
    FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_NOTIFY_INFORMATION,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadDirectoryChangesW,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};
use windows::core::PCWSTR;

const WATCH_BUF_BYTES: usize = 64 * 1024;
const COALESCE_MS: u64 = 150;

pub trait WatcherSink: Send + Sync + 'static {
    fn on_dirty(&self, path: WidePath, full_rescan: bool);
    fn on_unavailable(&self, path: WidePath);
}

struct HandleGuard(HANDLE);
impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub struct DirWatcher {
    stop_flag: Arc<AtomicBool>,
    stop_event: isize, // HANDLE raw
    thread: Option<JoinHandle<()>>,
}

impl DirWatcher {
    pub fn start(dir: WidePath, sink: Arc<dyn WatcherSink>) -> Option<Self> {
        let stop_event = unsafe { CreateEventW(None, true, false, None).ok()? };
        let stop_flag = Arc::new(AtomicBool::new(false));

        let stop_flag_c = Arc::clone(&stop_flag);
        let stop_ev_raw = stop_event.0 as isize;
        let dir_c = dir;

        let thread = thread::Builder::new()
            .name("lc-dir-watcher".into())
            .spawn(move || {
                watch_loop(dir_c, stop_flag_c, HANDLE(stop_ev_raw as *mut _), sink);
            })
            .ok()?;

        Some(Self {
            stop_flag,
            stop_event: stop_event.0 as isize,
            thread: Some(thread),
        })
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        let ev = HANDLE(self.stop_event as *mut _);
        if !ev.is_invalid() {
            unsafe {
                let _ = SetEvent(ev);
            }
        }
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
        if !ev.is_invalid() {
            unsafe {
                let _ = CloseHandle(ev);
            }
            self.stop_event = 0;
        }
    }
}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

fn watch_loop(
    dir: WidePath,
    stop_flag: Arc<AtomicBool>,
    stop_event: HANDLE,
    sink: Arc<dyn WatcherSink>,
) {
    let dir_z = dir.to_extended_wide_z();
    let dir_handle = match unsafe {
        CreateFileW(
            PCWSTR(dir_z.as_ptr()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            None,
        )
    } {
        Ok(h) => HandleGuard(h),
        Err(_) => {
            if !stop_flag.load(Ordering::Acquire) {
                sink.on_unavailable(dir);
            }
            return;
        }
    };

    let io_event = match unsafe { CreateEventW(None, true, false, None) } {
        Ok(e) => HandleGuard(e),
        Err(_) => return,
    };

    // 4-byte aligned 64 KiB buffer kept alive until after CancelIoEx + GetOverlappedResult drain!
    let mut buf = vec![0u32; WATCH_BUF_BYTES / 4];
    let notify_filter = FILE_NOTIFY_CHANGE_FILE_NAME
        | FILE_NOTIFY_CHANGE_DIR_NAME
        | FILE_NOTIFY_CHANGE_ATTRIBUTES
        | FILE_NOTIFY_CHANGE_SIZE
        | FILE_NOTIFY_CHANGE_LAST_WRITE;

    let mut pending_since: Option<Instant> = None;
    let mut pending_rescan = false;

    loop {
        if stop_flag.load(Ordering::Acquire) {
            break;
        }

        let mut overlapped = OVERLAPPED {
            hEvent: io_event.0,
            ..Default::default()
        };
        unsafe {
            let _ = windows::Win32::System::Threading::ResetEvent(io_event.0);
        }

        let issue_res = unsafe {
            ReadDirectoryChangesW(
                dir_handle.0,
                buf.as_mut_ptr() as *mut _,
                WATCH_BUF_BYTES as u32,
                false, // non-recursive!
                notify_filter,
                None,
                Some(&mut overlapped),
                None,
            )
        };
        if issue_res.is_err() {
            if !stop_flag.load(Ordering::Acquire) {
                sink.on_unavailable(dir);
            }
            break;
        }

        // Wait for either I/O completion, stop_event, or coalesce deadline
        let io_done = loop {
            if stop_flag.load(Ordering::Acquire) {
                cancel_and_drain(dir_handle.0, &mut overlapped);
                return;
            }
            let timeout_ms = if let Some(since) = pending_since {
                let elapsed = since.elapsed();
                let target = Duration::from_millis(COALESCE_MS);
                if elapsed >= target {
                    sink.on_dirty(dir.clone(), pending_rescan);
                    pending_since = None;
                    pending_rescan = false;
                    u32::MAX
                } else {
                    (target - elapsed).as_millis() as u32
                }
            } else {
                u32::MAX
            };

            let handles = [io_event.0, stop_event];
            let wait = unsafe { WaitForMultipleObjects(&handles, false, timeout_ms) };
            if wait == WAIT_OBJECT_0 {
                break true;
            } else if wait.0 == WAIT_OBJECT_0.0 + 1 {
                cancel_and_drain(dir_handle.0, &mut overlapped);
                return;
            } else {
                // Coalesce timer expired
                if pending_since.is_some() {
                    sink.on_dirty(dir.clone(), pending_rescan);
                    pending_since = None;
                    pending_rescan = false;
                }
            }
        };

        if !io_done {
            break;
        }

        let mut bytes_transferred = 0u32;
        let ov_res =
            unsafe { GetOverlappedResult(dir_handle.0, &overlapped, &mut bytes_transferred, true) };
        if ov_res.is_err() {
            if !stop_flag.load(Ordering::Acquire) {
                sink.on_unavailable(dir);
            }
            break;
        }

        if bytes_transferred == 0 {
            // Buffer overflow: rescan conservatively
            pending_rescan = true;
        } else {
            let byte_slice = unsafe {
                std::slice::from_raw_parts(buf.as_ptr() as *const u8, bytes_transferred as usize)
            };
            if has_unpaired_rename_or_ambiguous(byte_slice) {
                pending_rescan = true;
            }
        }
        if pending_since.is_none() {
            pending_since = Some(Instant::now());
        }
    }
}

fn cancel_and_drain(dir_handle: HANDLE, overlapped: &mut OVERLAPPED) {
    unsafe {
        let _ = CancelIoEx(dir_handle, Some(overlapped));
        let mut bytes = 0u32;
        let _ = GetOverlappedResult(dir_handle, overlapped, &mut bytes, true);
    }
}

fn has_unpaired_rename_or_ambiguous(bytes: &[u8]) -> bool {
    let mut offset = 0usize;
    let mut saw_old_rename = false;
    while offset + std::mem::size_of::<FILE_NOTIFY_INFORMATION>() <= bytes.len() {
        let info = unsafe { &*(bytes.as_ptr().add(offset) as *const FILE_NOTIFY_INFORMATION) };
        if info.Action == FILE_ACTION_RENAMED_OLD_NAME {
            if saw_old_rename {
                return true;
            }
            saw_old_rename = true;
        } else if info.Action == FILE_ACTION_RENAMED_NEW_NAME {
            if !saw_old_rename {
                return true;
            }
            saw_old_rename = false;
        }
        if info.NextEntryOffset == 0 {
            break;
        }
        offset = offset.saturating_add(info.NextEntryOffset as usize);
    }
    saw_old_rename
}
