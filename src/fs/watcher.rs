use crate::model::location::WidePath;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_FAILED, WAIT_OBJECT_0};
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
const COALESCE_BASE_MS: u64 = 150;
const COALESCE_MID_MS: u64 = 350;
const COALESCE_MAX_MS: u64 = 750;
const QUIET_RESET_MS: u64 = 2_000;
#[cfg(test)]
const DEFAULT_STOP_TIMEOUT_MS: u64 = 50;

#[inline]
fn adaptive_coalesce_ms(consecutive_flushes: u32) -> u64 {
    match consecutive_flushes {
        0 => COALESCE_BASE_MS,
        1 => COALESCE_MID_MS,
        _ => COALESCE_MAX_MS,
    }
}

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

struct StopEventHandle(HANDLE);
unsafe impl Send for StopEventHandle {}
unsafe impl Sync for StopEventHandle {}

impl StopEventHandle {
    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for StopEventHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn signal_flag(flag: &(Mutex<bool>, Condvar)) {
    if let Ok(mut state) = flag.0.lock() {
        *state = true;
        flag.1.notify_all();
    }
}

#[cfg(test)]
fn wait_flag(flag: &(Mutex<bool>, Condvar), timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    if let Ok(mut g) = flag.0.lock() {
        while !*g {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            let (ng, res) = flag
                .1
                .wait_timeout(g, rem)
                .unwrap_or_else(|e| e.into_inner());
            g = ng;
            if res.timed_out() && !*g {
                break;
            }
        }
        *g
    } else {
        false
    }
}

struct CompletionGuard(Arc<(Mutex<bool>, Condvar)>);
impl Drop for CompletionGuard {
    fn drop(&mut self) {
        signal_flag(&self.0);
    }
}

pub struct DirWatcher {
    stop_flag: Arc<AtomicBool>,
    stop_event: Option<Arc<StopEventHandle>>,
    #[cfg_attr(not(test), allow(dead_code))]
    armed: Arc<(Mutex<bool>, Condvar)>,
    #[allow(dead_code)]
    completed: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl DirWatcher {
    pub fn start(dir: WidePath, sink: Arc<dyn WatcherSink>) -> Option<Self> {
        let raw_ev = unsafe { CreateEventW(None, true, false, None).ok()? };
        let stop_event = Arc::new(StopEventHandle(raw_ev));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let armed = Arc::new((Mutex::new(false), Condvar::new()));
        let completed = Arc::new((Mutex::new(false), Condvar::new()));

        let stop_flag_c = Arc::clone(&stop_flag);
        let stop_ev_c = Arc::clone(&stop_event);
        let armed_c = Arc::clone(&armed);
        let completed_c = Arc::clone(&completed);
        let dir_c = dir;

        let thread = thread::Builder::new()
            .name("lc-dir-watcher".into())
            .spawn(move || {
                let _completed_guard = CompletionGuard(completed_c);
                let _armed_guard = CompletionGuard(Arc::clone(&armed_c));
                watch_loop(dir_c, stop_flag_c, &stop_ev_c, &armed_c, sink);
            })
            .ok()?;

        Some(Self {
            stop_flag,
            stop_event: Some(stop_event),
            armed,
            completed,
            thread: Some(thread),
        })
    }

    #[cfg(test)]
    pub fn wait_armed(&self, timeout: Duration) -> bool {
        wait_flag(&self.armed, timeout)
    }

    #[cfg(test)]
    pub fn stop_with_timeout(&mut self, timeout: Duration) -> bool {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(ref ev) = self.stop_event
            && !ev.raw().is_invalid()
        {
            unsafe {
                let _ = SetEvent(ev.raw());
            }
        }

        let finished = wait_flag(&self.completed, timeout);

        if let Some(h) = self.thread.take()
            && finished
        {
            let _ = h.join();
        }
        // Release our Arc<StopEventHandle>; CloseHandle runs only when the watch thread also drops it.
        self.stop_event = None;
        finished
    }

    /// Non-blocking watcher retirement for UI-thread drops (BL-006): signals the watcher
    /// thread to stop and detaches without waiting synchronously on slow/disconnected storage.
    pub fn retire_async(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(ref ev) = self.stop_event
            && !ev.raw().is_invalid()
        {
            unsafe {
                let _ = SetEvent(ev.raw());
            }
        }
        self.stop_event = None;
        let _ = self.thread.take();
    }

    #[cfg(test)]
    pub fn stop(&mut self) {
        let _ = self.stop_with_timeout(Duration::from_millis(DEFAULT_STOP_TIMEOUT_MS));
    }
}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        self.retire_async();
    }
}

fn watch_loop(
    dir: WidePath,
    stop_flag: Arc<AtomicBool>,
    stop_event: &StopEventHandle,
    armed: &(Mutex<bool>, Condvar),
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
    let mut armed_signaled = false;
    let mut consecutive_flushes = 0u32;
    let mut last_flush_at: Option<Instant> = None;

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
        if !armed_signaled {
            signal_flag(armed);
            armed_signaled = true;
        }

        // Wait for either I/O completion, stop_event, or adaptive coalesce deadline
        let io_done = loop {
            if stop_flag.load(Ordering::Acquire) {
                cancel_and_drain(dir_handle.0, &mut overlapped);
                return;
            }
            let timeout_ms = if let Some(since) = pending_since {
                if last_flush_at
                    .is_some_and(|t| t.elapsed() >= Duration::from_millis(QUIET_RESET_MS))
                {
                    consecutive_flushes = 0;
                }
                let elapsed = since.elapsed();
                let target = Duration::from_millis(adaptive_coalesce_ms(consecutive_flushes));
                if elapsed >= target {
                    sink.on_dirty(dir.clone(), pending_rescan);
                    pending_since = None;
                    pending_rescan = false;
                    consecutive_flushes = consecutive_flushes.saturating_add(1);
                    last_flush_at = Some(Instant::now());
                    u32::MAX
                } else {
                    (target - elapsed).as_millis() as u32
                }
            } else {
                u32::MAX
            };

            let handles = [io_event.0, stop_event.raw()];
            let wait = unsafe { WaitForMultipleObjects(&handles, false, timeout_ms) };
            if wait == WAIT_OBJECT_0 {
                break true;
            } else if wait.0 == WAIT_OBJECT_0.0 + 1 {
                cancel_and_drain(dir_handle.0, &mut overlapped);
                return;
            } else if wait == WAIT_FAILED {
                cancel_and_drain(dir_handle.0, &mut overlapped);
                if !stop_flag.load(Ordering::Acquire) {
                    sink.on_unavailable(dir);
                }
                return;
            } else {
                // Coalesce timer expired
                if pending_since.is_some() {
                    sink.on_dirty(dir.clone(), pending_rescan);
                    pending_since = None;
                    pending_rescan = false;
                    consecutive_flushes = consecutive_flushes.saturating_add(1);
                    last_flush_at = Some(Instant::now());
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

#[cfg(test)]
mod tests {
    use super::*;

    struct NoopSink;
    impl WatcherSink for NoopSink {
        fn on_dirty(&self, _path: WidePath, _full_rescan: bool) {}
        fn on_unavailable(&self, _path: WidePath) {}
    }

    #[test]
    fn stop_with_timeout_completes_cleanly_on_active_watcher() {
        let dir = std::env::temp_dir().join(format!(
            "lc-watcher-test-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let wp = WidePath::from_os_str(dir.as_os_str());
        let mut watcher = DirWatcher::start(wp, Arc::new(NoopSink)).expect("start watcher");
        std::thread::sleep(Duration::from_millis(20));
        let t0 = Instant::now();
        let finished = watcher.stop_with_timeout(Duration::from_millis(500));
        assert!(finished);
        assert!(t0.elapsed() < Duration::from_millis(500));
        // Idempotent second stop
        assert!(watcher.stop_with_timeout(Duration::from_millis(10)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_with_timeout_bounds_stuck_thread_and_preserves_stop_event_arc() {
        let raw_ev = unsafe { CreateEventW(None, true, false, None).unwrap() };
        let stop_event = Arc::new(StopEventHandle(raw_ev));
        let weak_ev = Arc::downgrade(&stop_event);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let completed = Arc::new((Mutex::new(false), Condvar::new()));

        let ev_c = Arc::clone(&stop_event);
        let completed_c = Arc::clone(&completed);
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let thread = thread::spawn(move || {
            let _guard = CompletionGuard(completed_c);
            let _keep_ev = ev_c;
            let _ = release_rx.recv_timeout(Duration::from_millis(300));
        });

        let mut watcher = DirWatcher {
            stop_flag,
            stop_event: Some(stop_event),
            armed: Arc::new((Mutex::new(false), Condvar::new())),
            completed,
            thread: Some(thread),
        };

        let t0 = Instant::now();
        let finished = watcher.stop_with_timeout(Duration::from_millis(30));
        assert!(!finished);
        assert!(t0.elapsed() < Duration::from_millis(150));
        // Watch thread still holds Arc<StopEventHandle> so HANDLE is not prematurely closed
        assert!(weak_ev.upgrade().is_some());

        let _ = release_tx.send(());
        std::thread::sleep(Duration::from_millis(40));
        assert!(weak_ev.upgrade().is_none());
    }

    #[test]
    fn wait_armed_unblocks_promptly_on_missing_directory() {
        let missing = std::env::temp_dir().join(format!(
            "lc-watcher-missing-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let wp = WidePath::from_os_str(missing.as_os_str());
        let mut watcher = DirWatcher::start(wp, Arc::new(NoopSink)).expect("start watcher");
        let t0 = Instant::now();
        assert!(watcher.wait_armed(Duration::from_millis(500)));
        assert!(t0.elapsed() < Duration::from_millis(250));
        watcher.stop();
    }

    #[test]
    fn adaptive_coalesce_backs_off_during_churn() {
        assert_eq!(adaptive_coalesce_ms(0), COALESCE_BASE_MS);
        assert_eq!(adaptive_coalesce_ms(1), COALESCE_MID_MS);
        assert_eq!(adaptive_coalesce_ms(2), COALESCE_MAX_MS);
        assert_eq!(adaptive_coalesce_ms(10), COALESCE_MAX_MS);
    }
}
