use crate::model::location::{WidePath, eq_ordinal_ignore_case};
use crate::shell::file_ops::{
    FileIdentity, FileStamp, capture_file_identity, find_locking_processes, format_win32_error,
    query_file_identity, stamp_from_info,
};
#[cfg(test)]
use crate::shell::ops_sta::StepCheck;
use crate::shell::ops_sta::{
    ChildProblems, ItemOutcome, ItemStatus, WriteRequest, WriteResult, WriteVerb,
};
use std::collections::HashMap;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_DISK_FULL, ERROR_FILE_EXISTS,
    ERROR_FILE_INVALID, ERROR_FILE_NOT_FOUND, ERROR_HANDLE_DISK_FULL, ERROR_HANDLE_EOF,
    ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_MORE_DATA,
    ERROR_NO_MORE_FILES, ERROR_NOT_SAME_DEVICE, ERROR_NOT_SUPPORTED, ERROR_PARTIAL_COPY,
    ERROR_PATH_NOT_FOUND, FILETIME, GetLastError, HANDLE, HWND, LPARAM, WIN32_ERROR, WPARAM,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, COPY_FILE_ALLOW_DECRYPTED_DESTINATION,
    COPY_FILE_ENABLE_SPARSE_COPY, COPY_FILE_FAIL_IF_EXISTS, COPYFILE2_CALLBACK_CHUNK_FINISHED,
    COPYFILE2_CALLBACK_STREAM_FINISHED, COPYFILE2_CALLBACK_STREAM_STARTED,
    COPYFILE2_EXTENDED_PARAMETERS, COPYFILE2_MESSAGE, COPYFILE2_MESSAGE_ACTION,
    COPYFILE2_PROGRESS_CANCEL, COPYFILE2_PROGRESS_CONTINUE, CREATE_NEW, CopyFile2,
    CreateDirectoryW, CreateFileW, DELETE, DeleteFileW, FILE_ATTRIBUTE_ARCHIVE,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SPARSE_FILE, FILE_ATTRIBUTE_SYSTEM,
    FILE_BASIC_INFO, FILE_BEGIN, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX, FILE_DISPOSITION_INFO_EX_FLAGS,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_SEQUENTIAL_SCAN,
    FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_INFO_BY_HANDLE_CLASS,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_NONE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_STREAM_INFO, FILE_WRITE_ATTRIBUTES, FIND_FIRST_EX_LARGE_FETCH, FileBasicInfo,
    FileDispositionInfo, FileDispositionInfoEx, FileStreamInfo, FindClose, FindExInfoBasic,
    FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, FlushFileBuffers,
    GETFINALPATHNAMEBYHANDLE_FLAGS, GetDiskFreeSpaceExW, GetFileAttributesW,
    GetFileInformationByHandle, GetFileInformationByHandleEx, GetFileSizeEx, GetFileTime,
    GetFinalPathNameByHandleW, INVALID_FILE_ATTRIBUTES, MOVE_FILE_FLAGS, MOVEFILE_REPLACE_EXISTING,
    MOVEFILE_WRITE_THROUGH, MoveFileExW, OPEN_EXISTING, ReadFile, RemoveDirectoryW, SetEndOfFile,
    SetFileAttributesW, SetFileInformationByHandle, SetFilePointerEx, SetFileTime, VOLUME_NAME_DOS,
    VOLUME_NAME_GUID, WIN32_FIND_DATAW, WriteFile,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::PCWSTR;

pub const WM_APP_OPS_CONFLICT: u32 = WM_APP + 3;
pub const WM_APP_OPS_LOCKED: u32 = WM_APP + 4;
pub const MAX_UNDO_PAIRS: usize = 2048;

const COPY_BUFFER_BYTES: usize = 4 * 1024 * 1024; // 4 MiB sequential buffer
const ERROR_NOT_SAME_DEVICE_CODE: u32 = 17;
/// Outcome shown for a folder that was about to go into itself.
const INTO_ITSELF: ItemStatus = ItemStatus::Failed(ERROR_INVALID_PARAMETER.0 as i32);
/// Outcome for something LightCommander itself refuses to do, such as following a reparse point.
/// Must not look like "access denied": administrator rights do not make it safe.
const REFUSED: ItemStatus = ItemStatus::Failed(ERROR_NOT_SUPPORTED.0 as i32);
/// Outcomes of `check_item_identity`. Trying again cannot help, so Undo gives up on such an item.
pub const ITEM_MISSING: ItemStatus = ItemStatus::Failed(ERROR_FILE_NOT_FOUND.0 as i32);
/// Undo or Redo copied the item to another volume, or a part of it, but could not remove it from
/// where it was.
pub const ITEM_IN_BOTH_PLACES: ItemStatus = ItemStatus::Failed(ERROR_PARTIAL_COPY.0 as i32);
pub const ITEM_REPLACED: ItemStatus = ItemStatus::Failed(ERROR_FILE_INVALID.0 as i32);
const ERROR_SHARING_VIOLATION_CODE: u32 = 32;
const ERROR_LOCK_VIOLATION_CODE: u32 = 33;
const PROGRESS_PUBLISH_INTERVAL: Duration = Duration::from_millis(25);

#[inline]
const fn is_name_surrogate_reparse(reparse_tag: u32) -> bool {
    (reparse_tag & 0x2000_0000) != 0
}

#[inline]
fn is_sharing_or_lock_error(code: i32) -> bool {
    let we = (code as u32) & 0xFFFF;
    we == ERROR_SHARING_VIOLATION_CODE || we == ERROR_LOCK_VIOLATION_CODE
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferPhase {
    Scanning,
    Transferring,
    Paused,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictResolution {
    Replace,
    Skip,
    KeepBoth,
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConflictDecision {
    pub resolution: ConflictResolution,
    pub apply_all: bool,
}

#[derive(Clone, Debug)]
pub struct ConflictPrompt {
    pub file_name: String,
    pub dst_path: String,
    pub src_size: u64,
    pub dst_size: u64,
    pub src_modified_ft: u64,
    pub dst_modified_ft: u64,
    pub is_folder_merge: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockedFileResolution {
    Retry,
    Skip,
    SkipAll,
    Cancel,
}

#[derive(Clone, Debug)]
pub struct LockedFilePrompt {
    pub file_name: String,
    #[allow(dead_code)]
    pub path: String,
    pub error_message: String,
    pub locking_processes: Vec<String>,
    /// Set if this is not about a file at all, but about a destination (`path`) that is too full.
    /// `Retry` then looks again, and `Skip` goes on anyway.
    pub shortage: Option<SpaceShortage>,
}

/// Bytes, as far as they are known. Compression and the like can make files smaller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpaceShortage {
    pub needed: u64,
    pub free: u64,
}

/// How much more space the destination volume needs while files are copied one after the other.
#[derive(Default)]
struct SpaceNeed {
    now: i64,
    most: i64,
}

impl SpaceNeed {
    /// `replaced` is the size of the file that the new one takes the place of. It is deleted only
    /// after the new one is complete, so for a moment both need space.
    fn add_file(&mut self, size: u64, replaced: u64) {
        let signed = |bytes: u64| i64::try_from(bytes).unwrap_or(i64::MAX);
        self.now = self.now.saturating_add(signed(size));
        self.most = self.most.max(self.now);
        self.now = self.now.saturating_sub(signed(replaced));
    }
}

/// What the user may still write to the volume of `dir`, or `None` if that cannot be found out.
fn free_space_for(dir: &WidePath) -> Option<u64> {
    let mut path = dir.to_extended_wide_z();
    path.pop();
    // Required for a network share.
    if path.last() != Some(&(b'\\' as u16)) {
        path.push(b'\\' as u16);
    }
    path.push(0);
    let (mut free, mut total) = (0u64, 0u64);
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(path.as_ptr()),
            Some(&mut free),
            Some(&mut total),
            None,
        )
        .ok()?;
    }
    // Some network drives report nothing but zeros.
    (total > 0).then_some(free)
}

#[derive(Clone, Debug)]
pub struct TransferSnapshot {
    pub verb: WriteVerb,
    pub phase: TransferPhase,
    pub source_dir: String,
    pub dest_dir: String,
    pub current_item: String,
    pub files_done: u64,
    pub files_total: u64,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current_file_done: u64,
    pub current_file_total: u64,
    pub speed_bps: f64,
    pub eta_secs: Option<u64>,
    pub is_paused: bool,
    pub is_cancelled: bool,
    pub queued_count: usize,
}

#[derive(Default)]
struct ConflictSlot {
    pending: Option<ConflictPrompt>,
    decision: Option<ConflictDecision>,
}

#[derive(Default)]
struct LockedFileSlot {
    pending: Option<LockedFilePrompt>,
    decision: Option<LockedFileResolution>,
}

pub struct TransferControl {
    cancel: AtomicBool,
    paused: AtomicBool,
    #[cfg(test)]
    pause_before_commit: AtomicBool,
    /// Copy as if `CopyFile2` did not support the source or destination.
    #[cfg(test)]
    force_plain_copy: AtomicBool,
    /// Copy as if the destination had no named streams.
    #[cfg(test)]
    drop_streams: AtomicBool,
    /// Treat the destination as another volume.
    #[cfg(test)]
    other_volume: AtomicBool,
    /// As if every item is on another volume, without its own name conflict question.
    #[cfg(test)]
    no_native_move: AtomicBool,
    #[cfg(test)]
    flushes: AtomicUsize,
    #[cfg(test)]
    fail_flush: AtomicBool,
    /// Runs once, between the last check of a copied source and its delete.
    #[cfg(test)]
    before_delete: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Delete as if the file system knew only the older request.
    #[cfg(test)]
    no_modern_delete: AtomicBool,
    /// Runs once, after `CopyFile2` copied the first block.
    #[cfg(test)]
    during_copy: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// As if the destination had only this much free space.
    #[cfg(test)]
    free_space: Mutex<Option<u64>>,
    pause_mu: Mutex<bool>,
    pause_cv: Condvar,
    conflict_mu: Mutex<ConflictSlot>,
    conflict_cv: Condvar,
    locked_mu: Mutex<LockedFileSlot>,
    locked_cv: Condvar,
    state_mu: Mutex<TransferSnapshot>,
}

impl TransferControl {
    pub fn new(verb: WriteVerb, source_dir: String, dest_dir: String) -> Arc<Self> {
        Arc::new(Self {
            cancel: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            #[cfg(test)]
            pause_before_commit: AtomicBool::new(false),
            #[cfg(test)]
            force_plain_copy: AtomicBool::new(false),
            #[cfg(test)]
            drop_streams: AtomicBool::new(false),
            #[cfg(test)]
            other_volume: AtomicBool::new(false),
            #[cfg(test)]
            no_native_move: AtomicBool::new(false),
            #[cfg(test)]
            flushes: AtomicUsize::new(0),
            #[cfg(test)]
            fail_flush: AtomicBool::new(false),
            #[cfg(test)]
            before_delete: Mutex::new(None),
            #[cfg(test)]
            no_modern_delete: AtomicBool::new(false),
            #[cfg(test)]
            during_copy: Mutex::new(None),
            #[cfg(test)]
            free_space: Mutex::new(None),
            pause_mu: Mutex::new(false),
            pause_cv: Condvar::new(),
            conflict_mu: Mutex::new(ConflictSlot::default()),
            conflict_cv: Condvar::new(),
            locked_mu: Mutex::new(LockedFileSlot::default()),
            locked_cv: Condvar::new(),
            state_mu: Mutex::new(TransferSnapshot {
                verb,
                phase: TransferPhase::Scanning,
                source_dir,
                dest_dir,
                current_item: String::new(),
                files_done: 0,
                files_total: 0,
                bytes_done: 0,
                bytes_total: 0,
                current_file_done: 0,
                current_file_total: 0,
                speed_bps: 0.0,
                eta_secs: None,
                is_paused: false,
                is_cancelled: false,
                queued_count: 0,
            }),
        })
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    pub fn set_paused(&self, pause: bool) {
        if let Ok(mut g) = self.pause_mu.lock() {
            *g = pause;
            self.paused.store(pause, Ordering::Release);
        }
        if let Ok(mut s) = self.state_mu.lock() {
            s.is_paused = pause;
            if s.phase != TransferPhase::Done {
                s.phase = if pause {
                    TransferPhase::Paused
                } else if s.files_total == 0 {
                    TransferPhase::Scanning
                } else {
                    TransferPhase::Transferring
                };
            }
        }
        self.pause_cv.notify_all();
    }

    pub fn toggle_pause(&self) -> bool {
        let next = !self.is_paused();
        self.set_paused(next);
        next
    }

    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Release);
        if let Ok(mut g) = self.pause_mu.lock() {
            *g = false;
            self.paused.store(false, Ordering::Release);
        }
        self.pause_cv.notify_all();
        if let Ok(mut c) = self.conflict_mu.lock() {
            c.pending = None;
            if c.decision.is_none() {
                c.decision = Some(ConflictDecision {
                    resolution: ConflictResolution::Cancel,
                    apply_all: false,
                });
            }
        }
        self.conflict_cv.notify_all();
        if let Ok(mut l) = self.locked_mu.lock() {
            l.pending = None;
            if l.decision.is_none() {
                l.decision = Some(LockedFileResolution::Cancel);
            }
        }
        self.locked_cv.notify_all();
        if let Ok(mut s) = self.state_mu.lock() {
            s.is_cancelled = true;
            s.is_paused = false;
        }
    }

    pub fn set_queued_count(&self, count: usize) {
        if let Ok(mut s) = self.state_mu.lock() {
            s.queued_count = count;
        }
    }

    pub fn wait_if_paused_or_cancelled(&self) -> (bool, Duration) {
        if self.cancel.load(Ordering::Acquire) {
            return (true, Duration::ZERO);
        }
        if !self.paused.load(Ordering::Acquire) {
            return (false, Duration::ZERO);
        }
        let started = Instant::now();
        if let Ok(mut g) = self.pause_mu.lock() {
            while *g && !self.cancel.load(Ordering::Acquire) {
                if let Ok(next) = self.pause_cv.wait(g) {
                    g = next;
                } else {
                    break;
                }
            }
        }
        (self.cancel.load(Ordering::Acquire), started.elapsed())
    }

    pub fn ask_conflict(&self, prompt: ConflictPrompt, owner_hwnd: HWND) -> ConflictDecision {
        if self.cancel.load(Ordering::Acquire) {
            return ConflictDecision {
                resolution: ConflictResolution::Cancel,
                apply_all: false,
            };
        }
        if owner_hwnd.0.is_null() {
            return ConflictDecision {
                resolution: ConflictResolution::Replace,
                apply_all: false,
            };
        }

        let mut g = self.conflict_mu.lock().unwrap_or_else(|e| e.into_inner());
        g.pending = Some(prompt);
        g.decision = None;
        unsafe {
            let _ = PostMessageW(Some(owner_hwnd), WM_APP_OPS_CONFLICT, WPARAM(0), LPARAM(0));
        }
        while g.decision.is_none() && !self.cancel.load(Ordering::Acquire) {
            g = self.conflict_cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        g.pending = None;
        g.decision.take().unwrap_or(ConflictDecision {
            resolution: ConflictResolution::Cancel,
            apply_all: false,
        })
    }

    pub fn take_pending_conflict(&self) -> Option<ConflictPrompt> {
        self.conflict_mu
            .lock()
            .ok()
            .and_then(|mut g| g.pending.take())
    }

    pub fn resolve_conflict(&self, decision: ConflictDecision) {
        if let Ok(mut g) = self.conflict_mu.lock() {
            g.pending = None;
            g.decision = Some(decision);
        }
        self.conflict_cv.notify_all();
    }

    pub fn ask_locked_file(
        &self,
        prompt: LockedFilePrompt,
        owner_hwnd: HWND,
    ) -> LockedFileResolution {
        if self.cancel.load(Ordering::Acquire) {
            return LockedFileResolution::Cancel;
        }
        if owner_hwnd.0.is_null() {
            return LockedFileResolution::Cancel;
        }

        let mut g = self.locked_mu.lock().unwrap_or_else(|e| e.into_inner());
        g.pending = Some(prompt);
        g.decision = None;
        unsafe {
            let _ = PostMessageW(Some(owner_hwnd), WM_APP_OPS_LOCKED, WPARAM(0), LPARAM(0));
        }
        while g.decision.is_none() && !self.cancel.load(Ordering::Acquire) {
            g = self.locked_cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        g.pending = None;
        g.decision.take().unwrap_or(LockedFileResolution::Cancel)
    }

    pub fn take_pending_locked_file(&self) -> Option<LockedFilePrompt> {
        self.locked_mu
            .lock()
            .ok()
            .and_then(|mut g| g.pending.take())
    }

    pub fn resolve_locked_file(&self, resolution: LockedFileResolution) {
        if let Ok(mut g) = self.locked_mu.lock() {
            g.pending = None;
            g.decision = Some(resolution);
        }
        self.locked_cv.notify_all();
    }

    pub fn snapshot(&self) -> TransferSnapshot {
        self.state_mu
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| TransferSnapshot {
                verb: WriteVerb::Copy,
                phase: TransferPhase::Done,
                source_dir: String::new(),
                dest_dir: String::new(),
                current_item: String::new(),
                files_done: 0,
                files_total: 0,
                bytes_done: 0,
                bytes_total: 0,
                current_file_done: 0,
                current_file_total: 0,
                speed_bps: 0.0,
                eta_secs: None,
                is_paused: false,
                is_cancelled: true,
                queued_count: 0,
            })
    }

    pub(crate) fn update_state(&self, f: impl FnOnce(&mut TransferSnapshot)) {
        if let Ok(mut g) = self.state_mu.lock() {
            f(&mut g);
        }
    }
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

struct FindGuard(HANDLE);

impl Drop for FindGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = FindClose(self.0);
            }
        }
    }
}

pub fn format_transfer_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    const TB: f64 = 1024.0 * 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else if b < TB {
        format!("{:.2} GB", b / GB)
    } else {
        format!("{:.2} TB", b / TB)
    }
}

pub fn format_transfer_speed(bps: f64) -> String {
    if !bps.is_finite() || bps <= 0.0 {
        return "-- MB/s".to_string();
    }
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    if bps >= GB {
        format!("{:.2} GB/s", bps / GB)
    } else if bps >= MB {
        format!("{:.1} MB/s", bps / MB)
    } else {
        format!("{:.0} KB/s", (bps / KB).max(1.0))
    }
}

pub fn format_eta(secs: Option<u64>) -> String {
    let Some(s) = secs else {
        return "Estimating…".to_string();
    };
    if s < 60 {
        format!("{s}s left")
    } else if s < 3600 {
        format!("{}m {:02}s left", s / 60, s % 60)
    } else {
        format!("{}h {:02}m left", s / 3600, (s % 3600) / 60)
    }
}

fn path_exists_any(path: &WidePath) -> bool {
    let ext = path.to_extended_wide_z();
    unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) != INVALID_FILE_ATTRIBUTES }
}

pub fn suggest_unique_copy_name(
    dest_dir: &WidePath,
    original_name: &str,
    is_dir: bool,
) -> WidePath {
    let (stem, ext) = if !is_dir
        && let Some(dot) = original_name.rfind('.')
        && dot > 0
        && dot + 1 < original_name.len()
    {
        (&original_name[..dot], &original_name[dot..])
    } else {
        (original_name, "")
    };

    let first_name = format!("{stem} - Copy{ext}");
    let first_u16: Vec<u16> = first_name.encode_utf16().collect();
    let first_path = dest_dir.join_child(&first_u16);
    if !path_exists_any(&first_path) {
        return first_path;
    }

    for n in 2..10_000u32 {
        let cand_name = format!("{stem} - Copy ({n}){ext}");
        let cand_u16: Vec<u16> = cand_name.encode_utf16().collect();
        let cand_path = dest_dir.join_child(&cand_u16);
        if !path_exists_any(&cand_path) {
            return cand_path;
        }
    }
    first_path
}

fn query_file_meta(path: &WidePath) -> (u64, u64) {
    let ext = path.to_extended_wide_z();
    let mut find = WIN32_FIND_DATAW::default();
    let h = unsafe {
        FindFirstFileExW(
            PCWSTR(ext.as_ptr()),
            FindExInfoBasic,
            &mut find as *mut _ as *mut _,
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    if let Ok(handle) = h
        && !handle.is_invalid()
    {
        let _fg = FindGuard(handle);
        let size = ((find.nFileSizeHigh as u64) << 32) | (find.nFileSizeLow as u64);
        let ft = ((find.ftLastWriteTime.dwHighDateTime as u64) << 32)
            | (find.ftLastWriteTime.dwLowDateTime as u64);
        return (size, ft);
    }
    (0, 0)
}

fn path_buf(path: &WidePath) -> PathBuf {
    let ext = path.to_extended_wide_z();
    PathBuf::from(OsString::from_wide(&ext[..ext.len() - 1]))
}

fn query_reparse_tag(path: &WidePath) -> u32 {
    let ext = path.to_extended_wide_z();
    let mut find = WIN32_FIND_DATAW::default();
    let h = unsafe {
        FindFirstFileExW(
            PCWSTR(ext.as_ptr()),
            FindExInfoBasic,
            &mut find as *mut _ as *mut _,
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    if let Ok(handle) = h
        && !handle.is_invalid()
    {
        let _fg = FindGuard(handle);
        if (find.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
            return find.dwReserved0;
        }
    }
    0
}

fn is_name_surrogate_path(path: &WidePath, attrs: u32) -> bool {
    if (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) == 0 {
        return false;
    }
    is_name_surrogate_reparse(query_reparse_tag(path))
}

/// Why `TransferCtx::scan_entry` stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScanError {
    Os(i32),
    /// The destination folder lies inside the source.
    DestinationInside,
}

/// `None` when the file system reports no usable file index: some servers send zero, and all ones
/// stands for an ID that does not fit in 64 bits.
fn usable_identity(info: &BY_HANDLE_FILE_INFORMATION) -> Option<FileIdentity> {
    let id = FileIdentity {
        volume_serial: info.dwVolumeSerialNumber,
        index_high: info.nFileIndexHigh,
        index_low: info.nFileIndexLow,
    };
    is_usable(&id).then_some(id)
}

fn is_usable(id: &FileIdentity) -> bool {
    let index = (id.index_high, id.index_low);
    index != (0, 0) && index != (u32::MAX, u32::MAX)
}

/// Identity of the item itself, not of what a link points at.
pub fn usable_identity_no_follow(path: &WidePath) -> Option<FileIdentity> {
    capture_file_identity(path).filter(is_usable)
}

fn handle_identity(h: HANDLE) -> Option<FileIdentity> {
    handle_stamp(h).map(|stamp| stamp.identity)
}

/// `None` when the file has no usable identity.
fn handle_stamp(h: HANDLE) -> Option<FileStamp> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(h, &mut info) }.ok()?;
    Some(stamp_from_info(&info)).filter(|stamp| is_usable(&stamp.identity))
}

/// What a path really refers to once junctions, `subst` drives and shares are resolved.
struct ResolvedEntry {
    id: Option<FileIdentity>,
    is_dir: bool,
    created: u64,
    links: u32,
    /// `\\?\Volume{guid}` prefix for local volumes. Tells cloned disks apart, which share serial
    /// numbers and file indexes.
    volume: Option<Vec<u16>>,
    final_path: Option<WidePath>,
}

impl ResolvedEntry {
    /// `None` when the path cannot be opened.
    fn open(path: &WidePath) -> Option<Self> {
        let ext = path.to_extended_wide_z();
        // Follows links, unlike `capture_file_identity`: the question is where data would land.
        let h = HandleGuard(
            unsafe {
                CreateFileW(
                    PCWSTR(ext.as_ptr()),
                    0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS,
                    None,
                )
            }
            .ok()?,
        );
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe { GetFileInformationByHandle(h.0, &mut info) }.ok()?;
        let volume = final_path_name(h.0, VOLUME_NAME_GUID).map(|p| {
            let end = p.iter().position(|&c| c == b'}' as u16);
            p[..end.map_or(p.len(), |i| i + 1)].to_vec()
        });
        let final_path = final_path_name(h.0, VOLUME_NAME_DOS).map(|p| {
            let s = String::from_utf16_lossy(&p[..p.len().min(8)]);
            if s.eq_ignore_ascii_case(r"\\?\UNC\") {
                let mut unc = vec![b'\\' as u16; 2];
                unc.extend_from_slice(&p[8..]);
                WidePath::from_slice(&unc)
            } else if s.starts_with(r"\\?\") {
                WidePath::from_slice(&p[4..])
            } else {
                WidePath::from_slice(&p)
            }
        });
        Some(Self {
            id: usable_identity(&info),
            is_dir: (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0,
            created: ((info.ftCreationTime.dwHighDateTime as u64) << 32)
                | info.ftCreationTime.dwLowDateTime as u64,
            links: info.nNumberOfLinks,
            volume,
            final_path,
        })
    }

    /// `None` when neither file indexes nor real paths can settle it.
    fn same_object(&self, other: &Self) -> Option<bool> {
        let (Some(a), Some(b)) = (self.id, other.id) else {
            let same_path = self
                .final_path
                .as_ref()
                .zip(other.final_path.as_ref())
                .is_some_and(|(a, b)| eq_ordinal_ignore_case(a.as_slice(), b.as_slice()));
            return same_path.then_some(true);
        };
        if a == b {
            return Some(match (&self.volume, &other.volume) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            });
        }
        // Two share names for one server folder may report different volume serials.
        Some(
            self.is_dir
                && other.is_dir
                && self.is_unc()
                && other.is_unc()
                && (a.index_high, a.index_low) == (b.index_high, b.index_low)
                && self.created != 0
                && self.created == other.created,
        )
    }

    /// Whether both are known to be on one volume.
    fn is_same_volume(&self, other: &Self) -> bool {
        match (&self.volume, &other.volume) {
            (Some(a), Some(b)) => a == b,
            _ => self
                .id
                .zip(other.id)
                .is_some_and(|(a, b)| a.volume_serial == b.volume_serial),
        }
    }

    fn is_same_object(&self, other: &Self) -> bool {
        self.same_object(other) == Some(true)
    }

    fn is_unc(&self) -> bool {
        self.final_path.as_ref().is_some_and(|p| p.is_unc())
    }
}

fn final_path_name(h: HANDLE, flags: GETFINALPATHNAMEBYHANDLE_FLAGS) -> Option<Vec<u16>> {
    let mut buf = vec![0u16; 512];
    loop {
        let len = unsafe { GetFinalPathNameByHandleW(h, &mut buf, flags) } as usize;
        if len == 0 {
            return None;
        }
        if len < buf.len() {
            buf.truncate(len);
            return Some(buf);
        }
        buf.resize(len + 1, 0);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SameEntry {
    Same,
    Different,
    /// Identity could not be read, so they may be the same.
    Unknown,
}

/// Whether two existing paths name one directory entry, so that replacing one with the other and
/// then deleting the source would destroy the only copy. Two hard links to one file in different
/// folders are `Different`: either can go without losing the other.
fn compare_entries(src: &WidePath, target: &WidePath) -> SameEntry {
    let (Some(a), Some(b)) = (ResolvedEntry::open(src), ResolvedEntry::open(target)) else {
        return SameEntry::Unknown;
    };
    match a.same_object(&b) {
        None => return SameEntry::Unknown,
        Some(false) => return SameEntry::Different,
        // Without an index the match was made on the full path, so links do not matter.
        Some(true) if a.links <= 1 || a.id.is_none() || b.id.is_none() => return SameEntry::Same,
        Some(true) => {}
    }
    let parent = |p: &WidePath| p.parent().and_then(|d| ResolvedEntry::open(&d));
    match (parent(src), parent(target)) {
        (Some(pa), Some(pb)) => match pa.same_object(&pb) {
            Some(true) => SameEntry::Same,
            Some(false) => SameEntry::Different,
            None => SameEntry::Unknown,
        },
        _ => SameEntry::Unknown,
    }
}

/// The destination folder and every existing folder above it, by both its given and real path.
struct DestinationChain {
    dir: Option<ResolvedEntry>,
    ancestors: Vec<ResolvedEntry>,
}

impl DestinationChain {
    fn open(dest_dir: &WidePath) -> Self {
        let dir = ResolvedEntry::open(dest_dir);
        let mut ancestors = Vec::new();
        let real = dir.as_ref().and_then(|d| d.final_path.clone());
        for start in [Some(dest_dir.clone()), real].into_iter().flatten() {
            let mut cur = Some(start);
            while let Some(p) = cur {
                ancestors.extend(ResolvedEntry::open(&p));
                cur = p.parent();
            }
        }
        Self { dir, ancestors }
    }

    /// Whether the destination is the folder `src` or lies inside it.
    fn is_inside(&self, src: &WidePath) -> bool {
        ResolvedEntry::open(src)
            .is_some_and(|s| self.ancestors.iter().any(|a| a.is_same_object(&s)))
    }

    fn is_dir(&self, path: &WidePath) -> bool {
        self.dir
            .as_ref()
            .zip(ResolvedEntry::open(path).as_ref())
            .is_some_and(|(d, p)| d.is_same_object(p))
    }

    /// Folders above a share root cannot be opened, so `ancestors` may be incomplete for a
    /// network destination. The source tree is searched for the destination instead.
    fn is_incomplete(&self) -> bool {
        !self.is_identified()
            || self
                .dir
                .as_ref()
                .is_none_or(|d| d.final_path.is_none() || d.is_unc())
    }

    /// Without this, even searching the source tree may miss the destination.
    fn is_identified(&self) -> bool {
        self.dir.as_ref().is_some_and(|d| d.id.is_some())
    }
}

fn into_itself_message(src: &WidePath) -> String {
    format!(
        "Cannot copy or move '{}' into itself or a subfolder.",
        src.display_name()
    )
}

static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_staging_path(dest_dir: &WidePath) -> WidePath {
    let pid = std::process::id();
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let name: Vec<u16> = format!(".lc-stage-{pid}-{seq}.tmp")
        .encode_utf16()
        .collect();
    dest_dir.join_child(&name)
}

/// `CopyFile2` gives the staging file the attributes of the source, and a read-only file cannot be
/// deleted.
fn discard_staging_file(stage_ext: &[u16]) {
    let stage = PCWSTR(stage_ext.as_ptr());
    unsafe {
        if DeleteFileW(stage).is_err() {
            let _ = SetFileAttributesW(stage, FILE_ATTRIBUTE_NORMAL);
            let _ = DeleteFileW(stage);
        }
    }
}

struct SourceInfo {
    size: u64,
    attrs: u32,
    /// Creation, last access and last write.
    times: Option<[FILETIME; 3]>,
}

enum Staged {
    Done(WidePath),
    Stopped(ItemStatus),
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopyStop {
    Cancelled,
    /// `CopyFile2` opened another file than the one that was checked, or the file changed length
    /// while it was read. For a file that shrank it would keep the old length, padded with zeros.
    Untrusted,
}

struct CopyWatch<'w, 'a> {
    ctx: &'w mut TransferCtx<'a>,
    name: &'w str,
    source: &'w SourceInfo,
    created_stage: bool,
    stop: Option<CopyStop>,
}

impl CopyWatch<'_, '_> {
    fn on_message(&mut self, message: &COPYFILE2_MESSAGE) {
        const MAIN_STREAM: u32 = 1;
        match message.Type {
            COPYFILE2_CALLBACK_STREAM_STARTED => {
                let m = unsafe { message.Info.StreamStarted };
                self.created_stage = true;
                // CopyFile2 opens the source by path, so it may have been replaced since.
                if handle_identity(m.hSourceFile) != self.ctx.copied_src.map(|s| s.identity) {
                    self.stop = Some(CopyStop::Untrusted);
                } else if m.dwStreamNumber == MAIN_STREAM
                    && let Some([created, accessed, _]) = &self.source.times
                {
                    // CopyFile2 itself keeps only the last write time.
                    let _ = unsafe {
                        SetFileTime(m.hDestinationFile, Some(created), Some(accessed), None)
                    };
                }
            }
            COPYFILE2_CALLBACK_CHUNK_FINISHED => {
                #[cfg(test)]
                if let Some(hook) = self.ctx.control.during_copy.lock().unwrap().take() {
                    hook();
                }
                let m = unsafe { message.Info.ChunkFinished };
                // Totals count main streams only.
                if m.dwStreamNumber == MAIN_STREAM {
                    self.ctx.bytes_done += m.uliChunkSize;
                    self.ctx.publish_progress(
                        TransferPhase::Transferring,
                        self.name,
                        m.uliStreamBytesTransferred,
                        self.source.size,
                        false,
                    );
                }
            }
            COPYFILE2_CALLBACK_STREAM_FINISHED => {
                let m = unsafe { message.Info.StreamFinished };
                let mut size = 0i64;
                let known = unsafe { GetFileSizeEx(m.hSourceFile, &mut size) }.is_ok();
                if m.uliStreamBytesTransferred != m.uliStreamSize
                    || !known
                    || size as u64 != m.uliStreamSize
                {
                    self.stop = Some(CopyStop::Untrusted);
                } else {
                    self.ctx.flush_copy(m.hDestinationFile);
                }
            }
            _ => {}
        }
        if self.stop.is_none() && self.ctx.wait_pause_or_cancel() {
            self.stop = Some(CopyStop::Cancelled);
        }
    }
}

/// `CopyFile2` calls this on the thread that called it, before it returns.
unsafe extern "system" fn copyfile2_progress(
    message: *const COPYFILE2_MESSAGE,
    watch: *const std::ffi::c_void,
) -> COPYFILE2_MESSAGE_ACTION {
    let watch = unsafe { &mut *watch.cast_mut().cast::<CopyWatch<'_, '_>>() };
    watch.on_message(unsafe { &*message });
    if watch.stop.is_some() {
        COPYFILE2_PROGRESS_CANCEL
    } else {
        COPYFILE2_PROGRESS_CONTINUE
    }
}

/// Whether to ask `CopyFile2` to skip the holes of a sparse file. Online-only cloud files are sparse
/// too, and their holes stand for content that is not on the disk yet, not for zeros.
fn wants_sparse_copy(attrs: u32) -> bool {
    let not_local = FILE_ATTRIBUTE_REPARSE_POINT
        | FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
        | FILE_ATTRIBUTE_RECALL_ON_OPEN;
    (attrs & FILE_ATTRIBUTE_SPARSE_FILE.0) != 0 && (attrs & not_local.0) == 0
}

/// Name and size of each named stream whose loss matters. The Mark of the Web does not: nearly every
/// download has one, and keeping the source for it would make moves to a USB stick useless. `None`
/// when the streams cannot be listed.
fn important_streams(h: HANDLE) -> Option<Vec<(Vec<u16>, i64)>> {
    let mut buf = vec![0u64; 512];
    loop {
        let res = unsafe {
            GetFileInformationByHandleEx(
                h,
                FileStreamInfo,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
            )
        };
        let Err(e) = res else { break };
        match WIN32_ERROR((e.code().0 as u32) & 0xFFFF) {
            ERROR_MORE_DATA | ERROR_INSUFFICIENT_BUFFER if buf.len() < (1 << 20) => {
                buf = vec![0u64; buf.len() * 4];
            }
            // No streams at all, or a file system that has none.
            ERROR_HANDLE_EOF
            | ERROR_INVALID_PARAMETER
            | ERROR_INVALID_FUNCTION
            | ERROR_NOT_SUPPORTED => return Some(Vec::new()),
            _ => return None,
        }
    }
    let ignored =
        ["::$DATA", ":Zone.Identifier:$DATA"].map(|n| n.encode_utf16().collect::<Vec<_>>());
    let mut streams = Vec::new();
    let mut entry = buf.as_ptr().cast::<u8>();
    loop {
        // The system returns entries that are aligned and lie completely within the buffer.
        let (next, name, size) = unsafe {
            let info = entry.cast::<FILE_STREAM_INFO>();
            let len = (*info).StreamNameLength as usize / 2;
            let name = std::slice::from_raw_parts((&raw const (*info).StreamName).cast(), len);
            ((*info).NextEntryOffset, name, (*info).StreamSize)
        };
        if !ignored.iter().any(|i| eq_ordinal_ignore_case(i, name)) {
            streams.push((name.to_vec(), size));
        }
        if next == 0 {
            return Some(streams);
        }
        entry = unsafe { entry.add(next as usize) };
    }
}

/// Whether deleting the open source would lose streams that its copy does not have. True as well when
/// that cannot be determined. The destination may have dropped them without an error.
fn streams_are_missing(src: HANDLE, copy_ext: &[u16]) -> bool {
    let Some(wanted) = important_streams(src) else {
        return true;
    };
    if wanted.is_empty() {
        return false;
    }
    let copy = unsafe {
        CreateFileW(
            PCWSTR(copy_ext.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    };
    let arrived = copy.ok().and_then(|h| important_streams(HandleGuard(h).0));
    arrived.is_none_or(|arrived| {
        !wanted.iter().all(|(name, size)| {
            arrived
                .iter()
                .any(|(n, s)| s == size && eq_ordinal_ignore_case(n, name))
        })
    })
}

fn create_staging_file(dest_dir: &WidePath) -> std::result::Result<(WidePath, HandleGuard), i32> {
    let mut last_err = ERROR_FILE_EXISTS.0 as i32;
    for _ in 0..64 {
        let stage_path = next_staging_path(dest_dir);
        let stage_ext = stage_path.to_extended_wide_z();
        match unsafe {
            CreateFileW(
                PCWSTR(stage_ext.as_ptr()),
                FILE_GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        } {
            Ok(h) if !h.is_invalid() => return Ok((stage_path, HandleGuard(h))),
            Ok(_) => return Err(5),
            Err(e) => {
                last_err = e.code().0;
                let we = WIN32_ERROR((e.code().0 as u32) & 0xFFFF);
                if we == ERROR_FILE_EXISTS || we == ERROR_ALREADY_EXISTS {
                    continue;
                }
                return Err(last_err);
            }
        }
    }
    Err(last_err)
}

fn win32_error(e: &windows::core::Error) -> WIN32_ERROR {
    WIN32_ERROR((e.code().0 as u32) & 0xFFFF)
}

fn set_file_info<T>(
    h: HANDLE,
    class: FILE_INFO_BY_HANDLE_CLASS,
    info: &T,
) -> windows::core::Result<()> {
    let size = std::mem::size_of::<T>() as u32;
    unsafe { SetFileInformationByHandle(h, class, std::ptr::from_ref(info).cast(), size) }
}

/// Why a copied source is still there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeleteRefused {
    /// Deleting it could lose data.
    Keep(&'static str),
    Os(i32),
}

fn commit_replace_file(
    src_or_stage_ext: &[u16],
    target: &WidePath,
    target_ext: &[u16],
    expected_dst_id: Option<FileIdentity>,
    flags: MOVE_FILE_FLAGS,
) -> std::result::Result<(), (ItemStatus, Option<String>)> {
    let tgt_attrs = unsafe { GetFileAttributesW(PCWSTR(target_ext.as_ptr())) };
    if tgt_attrs != INVALID_FILE_ATTRIBUTES && (tgt_attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
        return Err((
            REFUSED,
            Some(format!(
                "Cannot replace directory '{}' with a file.",
                target.display_name()
            )),
        ));
    }
    let current_id = capture_file_identity(target);
    if expected_dst_id.is_none() || current_id != expected_dst_id {
        return Err((
            ItemStatus::Failed(ERROR_ALREADY_EXISTS.0 as i32),
            Some(format!(
                "Destination '{}' changed after conflict confirmation.",
                target.display_name()
            )),
        ));
    }
    let mask = FILE_ATTRIBUTE_READONLY.0 | FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0;
    let cleared = tgt_attrs != INVALID_FILE_ATTRIBUTES && (tgt_attrs & mask) != 0;
    if cleared {
        unsafe {
            let _ = SetFileAttributesW(
                PCWSTR(target_ext.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES((tgt_attrs & !mask) | FILE_ATTRIBUTE_NORMAL.0),
            );
        }
    }
    if let Err(e) = unsafe {
        MoveFileExW(
            PCWSTR(src_or_stage_ext.as_ptr()),
            PCWSTR(target_ext.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | flags,
        )
    } {
        if cleared {
            unsafe {
                let _ = SetFileAttributesW(
                    PCWSTR(target_ext.as_ptr()),
                    FILE_FLAGS_AND_ATTRIBUTES(tgt_attrs),
                );
            }
        }
        return Err((ItemStatus::Failed(e.code().0), None));
    }
    Ok(())
}

fn move_unique_keep_both(
    src_or_stage_ext: &[u16],
    dest_dir: &WidePath,
    name: &str,
    is_dir: bool,
    initial_target: Option<WidePath>,
    flags: MOVE_FILE_FLAGS,
) -> std::result::Result<WidePath, i32> {
    let mut last_err = ERROR_ALREADY_EXISTS.0 as i32;
    let mut candidate =
        initial_target.unwrap_or_else(|| suggest_unique_copy_name(dest_dir, name, is_dir));
    for attempt in 0..64 {
        if attempt > 0 {
            candidate = suggest_unique_copy_name(dest_dir, name, is_dir);
        }
        let cand_ext = candidate.to_extended_wide_z();
        match unsafe {
            MoveFileExW(
                PCWSTR(src_or_stage_ext.as_ptr()),
                PCWSTR(cand_ext.as_ptr()),
                flags,
            )
        } {
            Ok(()) => return Ok(candidate),
            Err(e) => {
                last_err = e.code().0;
                let we = WIN32_ERROR((e.code().0 as u32) & 0xFFFF);
                if we == ERROR_ALREADY_EXISTS || we == ERROR_FILE_EXISTS {
                    continue;
                }
                return Err(last_err);
            }
        }
    }
    Err(last_err)
}

fn apply_preserved_attrs(target_ext: &[u16], src_attrs: u32) {
    if src_attrs != INVALID_FILE_ATTRIBUTES {
        let preserve_mask = FILE_ATTRIBUTE_READONLY.0
            | FILE_ATTRIBUTE_HIDDEN.0
            | FILE_ATTRIBUTE_SYSTEM.0
            | FILE_ATTRIBUTE_ARCHIVE.0
            | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED.0;
        let safe_attrs = src_attrs & preserve_mask;
        if safe_attrs != 0 {
            unsafe {
                let _ = SetFileAttributesW(
                    PCWSTR(target_ext.as_ptr()),
                    FILE_FLAGS_AND_ATTRIBUTES(safe_attrs),
                );
            }
        }
    }
}

fn strip_readonly(path: &WidePath) {
    let ext = path.to_extended_wide_z();
    let attrs = unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) };
    if attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_READONLY.0) != 0 {
        unsafe {
            let _ = SetFileAttributesW(
                PCWSTR(ext.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(attrs & !FILE_ATTRIBUTE_READONLY.0),
            );
        }
    }
}

/// Size of a file or of everything below a folder, without following junctions or symlinks.
/// Stops early once the total exceeds `enough`. `None` when it cannot be determined: something
/// was unreadable or `cancelled` returned true. A missing item counts as empty so that the
/// operation itself reports it.
pub fn measure_size_no_follow(
    path: &WidePath,
    enough: u64,
    cancelled: &dyn Fn() -> bool,
) -> Option<u64> {
    let list = |pattern: &[u16], find: &mut WIN32_FIND_DATAW| unsafe {
        FindFirstFileExW(
            PCWSTR(pattern.as_ptr()),
            FindExInfoBasic,
            find as *mut _ as *mut _,
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
        .map(FindGuard)
    };
    let mut find = WIN32_FIND_DATAW::default();
    if let Err(e) = list(&path.to_extended_wide_z(), &mut find) {
        let code = (e.code().0 as u32) & 0xFFFF;
        // ERROR_PATH_NOT_FOUND is 3.
        return (code == ERROR_FILE_NOT_FOUND.0 || code == 3).then_some(0);
    }
    let is_link = |f: &WIN32_FIND_DATAW| {
        f.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
            && is_name_surrogate_reparse(f.dwReserved0)
    };
    let is_dir = |f: &WIN32_FIND_DATAW| f.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
    let size =
        |f: &WIN32_FIND_DATAW| (u64::from(f.nFileSizeHigh) << 32) | u64::from(f.nFileSizeLow);
    if is_link(&find) {
        return Some(0);
    }
    if !is_dir(&find) {
        return Some(size(&find));
    }
    let mut total = 0u64;
    // One open listing per level, so memory depends on depth and not on the number of folders.
    let open = |dir: WidePath, find: &mut WIN32_FIND_DATAW| {
        let pattern = dir.join_child(&[b'*' as u16]).to_extended_wide_z();
        list(&pattern, find).ok().map(|guard| (dir, guard))
    };
    let mut levels = vec![open(path.clone(), &mut find)?];
    while let Some((dir, guard)) = levels.last() {
        if cancelled() {
            return None;
        }
        let name = find_entry_name(&find);
        if !is_dot_or_dotdot(&name) && !is_link(&find) {
            if is_dir(&find) {
                let child = open(dir.join_child(&name), &mut find)?;
                levels.push(child);
                continue;
            }
            total = total.saturating_add(size(&find));
            if total > enough {
                return Some(total);
            }
        }
        let mut handle = guard.0;
        while unsafe { FindNextFileW(handle, &mut find) }.is_err() {
            if unsafe { GetLastError() } != ERROR_NO_MORE_FILES {
                return None;
            }
            levels.pop();
            let Some((_, parent)) = levels.last() else {
                return Some(total);
            };
            handle = parent.0;
        }
    }
    Some(total)
}

fn find_entry_name(find: &WIN32_FIND_DATAW) -> Vec<u16> {
    let len = find
        .cFileName
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(find.cFileName.len());
    find.cFileName[..len].to_vec()
}

fn is_dot_or_dotdot(name: &[u16]) -> bool {
    (name.len() == 1 && name[0] == b'.' as u16)
        || (name.len() == 2 && name[0] == b'.' as u16 && name[1] == b'.' as u16)
}

struct TransferCtx<'a> {
    control: &'a Arc<TransferControl>,
    owner_hwnd: HWND,
    rename_on_collision: bool,
    remembered_file_conflict: Option<ConflictResolution>,
    remembered_folder_conflict: Option<ConflictResolution>,
    skip_all_locked: bool,
    /// Set when the current top-level folder went into a folder that already existed.
    merged_into_existing: bool,
    child_problems: ChildProblems,
    /// Index of the current top-level source, and those for `ChildProblems::not_for_retry`.
    source_index: usize,
    not_for_retry: Vec<usize>,
    /// Destination folder to look for inside source trees; see `DestinationChain::is_incomplete`.
    dest_to_find: Option<ResolvedEntry>,
    /// Folder levels below the current top-level source, and the most seen while scanning it.
    depth: usize,
    max_depth: usize,
    /// Ends the copy of a folder into itself when the destination could not be identified: such a
    /// copy goes deeper than the source was when scanned.
    depth_limit: Option<usize>,
    /// The file that `copy_single_file` read last, as it was before reading started.
    copied_src: Option<FileStamp>,
    /// Why a move must not delete that file although it was copied.
    keep_source: Option<&'static str>,
    /// Set for a move to another volume: the copy must be on the disk before its source is
    /// deleted, or a power failure could lose both.
    flush_copies: bool,
    /// Set for a folder that is merged into another one on the same volume: what does not exist
    /// there yet is renamed instead of copied and deleted.
    can_rename: bool,
    /// Exact path for the current top-level source, instead of its own name in the destination.
    exact_target: Option<WidePath>,
    /// The current top-level source and the identity it must have, if that has to be checked.
    expected_source: Option<(WidePath, Option<FileIdentity>)>,
    /// Something of the current item is at the destination while its source is still there.
    in_both_places: bool,
    /// Files and bytes that the scan counted for each folder below such a source, itself included.
    /// A renamed folder is never listed, so progress needs its totals.
    scanned_folders: HashMap<WidePath, (u64, u64)>,
    buf: Vec<u8>,
    active_started: Instant,
    paused_accum: Duration,
    last_publish: Instant,
    files_done: u64,
    files_total: u64,
    bytes_done: u64,
    bytes_total: u64,
    smoothed_bps: f64,
}

impl<'a> TransferCtx<'a> {
    fn new(control: &'a Arc<TransferControl>, owner_hwnd: HWND, rename_on_collision: bool) -> Self {
        Self::new_with_buf_cap(control, owner_hwnd, rename_on_collision, COPY_BUFFER_BYTES)
    }

    fn new_without_buffer(control: &'a Arc<TransferControl>, owner_hwnd: HWND) -> Self {
        Self::new_with_buf_cap(control, owner_hwnd, false, 0)
    }

    fn new_with_buf_cap(
        control: &'a Arc<TransferControl>,
        owner_hwnd: HWND,
        rename_on_collision: bool,
        buf_cap: usize,
    ) -> Self {
        let now = Instant::now();
        Self {
            control,
            owner_hwnd,
            rename_on_collision,
            remembered_file_conflict: None,
            remembered_folder_conflict: None,
            skip_all_locked: false,
            merged_into_existing: false,
            child_problems: ChildProblems::default(),
            source_index: 0,
            not_for_retry: Vec::new(),
            dest_to_find: None,
            depth: 0,
            max_depth: 0,
            depth_limit: None,
            copied_src: None,
            keep_source: None,
            flush_copies: false,
            can_rename: false,
            exact_target: None,
            expected_source: None,
            in_both_places: false,
            scanned_folders: HashMap::new(),
            buf: vec![0u8; buf_cap],
            active_started: now,
            paused_accum: Duration::ZERO,
            last_publish: now.checked_sub(PROGRESS_PUBLISH_INTERVAL).unwrap_or(now),
            files_done: 0,
            files_total: 0,
            bytes_done: 0,
            bytes_total: 0,
            smoothed_bps: 0.0,
        }
    }

    fn wait_pause_or_cancel(&mut self) -> bool {
        let (cancelled, paused_dur) = self.control.wait_if_paused_or_cancelled();
        self.paused_accum += paused_dur;
        cancelled
    }

    fn update_speed_and_eta(&mut self) -> (f64, Option<u64>) {
        let active_secs = self
            .active_started
            .elapsed()
            .saturating_sub(self.paused_accum)
            .as_secs_f64();
        if active_secs < 0.05 || self.bytes_done == 0 {
            return (0.0, None);
        }
        let instant_bps = self.bytes_done as f64 / active_secs;
        self.smoothed_bps = if self.smoothed_bps <= 0.0 {
            instant_bps
        } else {
            self.smoothed_bps * 0.7 + instant_bps * 0.3
        };
        let remaining = self.bytes_total.saturating_sub(self.bytes_done);
        let eta = if self.smoothed_bps > 1.0 {
            Some((remaining as f64 / self.smoothed_bps).ceil() as u64)
        } else {
            None
        };
        (self.smoothed_bps, eta)
    }

    fn publish_progress(
        &mut self,
        phase: TransferPhase,
        current_item: &str,
        cur_done: u64,
        cur_total: u64,
        force: bool,
    ) {
        if !force && self.last_publish.elapsed() < PROGRESS_PUBLISH_INTERVAL {
            return;
        }
        self.last_publish = Instant::now();
        let (bps, eta) = self.update_speed_and_eta();
        let files_done = self.files_done;
        let files_total = self.files_total;
        let bytes_done = self.bytes_done;
        let bytes_total = self.bytes_total;
        let is_paused = self.control.is_paused();
        let is_cancelled = self.control.is_cancelled();
        let eff_phase = if is_paused && phase != TransferPhase::Done {
            TransferPhase::Paused
        } else {
            phase
        };
        self.control.update_state(|s| {
            s.phase = eff_phase;
            if !current_item.is_empty() {
                s.current_item = current_item.to_string();
            }
            s.files_done = files_done;
            s.files_total = files_total;
            s.bytes_done = bytes_done;
            s.bytes_total = bytes_total;
            s.current_file_done = cur_done;
            s.current_file_total = cur_total;
            s.speed_bps = bps;
            s.eta_secs = eta;
            s.is_paused = is_paused;
            s.is_cancelled = is_cancelled;
        });
    }

    /// The current top-level folder must not be tried again as a whole.
    fn exclude_from_retry(&mut self) {
        if self.not_for_retry.last() != Some(&self.source_index) {
            self.not_for_retry.push(self.source_index);
        }
    }

    /// To be called for everything inside a top-level folder.
    fn note_child_status(&mut self, status: ItemStatus) {
        if status != ItemStatus::Completed && !status.is_access_denied() {
            self.exclude_from_retry();
        }
    }

    fn excluded_sources(&self, sources: &[WidePath]) -> Vec<WidePath> {
        let of = |&i: &usize| sources[i].clone();
        self.not_for_retry.iter().map(of).collect()
    }

    fn resolve_conflict(
        &mut self,
        src: &WidePath,
        dst: &WidePath,
        is_folder_merge: bool,
    ) -> ConflictResolution {
        let (src_size, src_ft) = if is_folder_merge {
            (0, query_file_meta(src).1)
        } else {
            query_file_meta(src)
        };
        self.resolve_conflict_with_meta(src, dst, src_size, src_ft, is_folder_merge)
    }

    fn resolve_conflict_with_meta(
        &mut self,
        src: &WidePath,
        dst: &WidePath,
        src_size: u64,
        src_ft: u64,
        is_folder_merge: bool,
    ) -> ConflictResolution {
        let choice = self.choose_resolution(src, dst, src_size, src_ft, is_folder_merge);
        // A retry would not know of the other name, and would go into the existing folder.
        if choice == ConflictResolution::KeepBoth && (is_folder_merge || self.depth > 0) {
            self.exclude_from_retry();
        }
        choice
    }

    fn choose_resolution(
        &mut self,
        src: &WidePath,
        dst: &WidePath,
        src_size: u64,
        src_ft: u64,
        is_folder_merge: bool,
    ) -> ConflictResolution {
        let remembered = if is_folder_merge {
            self.remembered_folder_conflict
        } else {
            self.remembered_file_conflict
        };
        if let Some(res) = remembered {
            return res;
        }
        let (dst_size, dst_ft) = if is_folder_merge {
            (0, query_file_meta(dst).1)
        } else {
            query_file_meta(dst)
        };
        let prompt = ConflictPrompt {
            file_name: src.display_name(),
            dst_path: dst.to_string_lossy(),
            src_size,
            dst_size,
            src_modified_ft: src_ft,
            dst_modified_ft: dst_ft,
            is_folder_merge,
        };
        let decision = self.control.ask_conflict(prompt, self.owner_hwnd);
        if decision.apply_all && decision.resolution != ConflictResolution::Cancel {
            if is_folder_merge {
                self.remembered_folder_conflict = Some(decision.resolution);
            } else {
                self.remembered_file_conflict = Some(decision.resolution);
            }
        }
        if decision.resolution == ConflictResolution::Cancel {
            self.control.request_cancel();
        }
        decision.resolution
    }

    fn ask_retry_if_locked(&mut self, path: &WidePath, code: i32) -> Option<LockedFileResolution> {
        if !is_sharing_or_lock_error(code) || self.owner_hwnd.0.is_null() {
            return None;
        }
        if self.skip_all_locked {
            return Some(LockedFileResolution::Skip);
        }
        let prompt = LockedFilePrompt {
            file_name: path.display_name(),
            path: path.to_string_lossy(),
            error_message: format_win32_error(code as u32),
            locking_processes: find_locking_processes(path),
            shortage: None,
        };
        let res = self.control.ask_locked_file(prompt, self.owner_hwnd);
        match res {
            LockedFileResolution::SkipAll => {
                self.skip_all_locked = true;
                Some(LockedFileResolution::Skip)
            }
            LockedFileResolution::Cancel => {
                self.control.request_cancel();
                Some(LockedFileResolution::Cancel)
            }
            other => Some(other),
        }
    }

    fn free_space(&self, dest_dir: &WidePath) -> Option<u64> {
        #[cfg(test)]
        if let Some(free) = *self.control.free_space.lock().unwrap() {
            return Some(free);
        }
        free_space_for(dest_dir)
    }

    /// Asks the user what to do if the scanned items do not fit in `dest_dir`. Nothing is asked if
    /// the free space is unknown. `items` are the sources that need space there, each with the
    /// folder or file of the same name that it goes into or replaces, if it may do that.
    fn check_space(
        &mut self,
        dest_dir: &WidePath,
        scanned_bytes: u64,
        items: &[(&WidePath, Option<WidePath>)],
    ) {
        if self.owner_hwnd.0.is_null() {
            return;
        }
        while let Some(free) = self.free_space(dest_dir) {
            if scanned_bytes <= free {
                return;
            }
            // Only now is it worth the time to look for files that are replaced.
            let mut need = SpaceNeed::default();
            for (src, target) in items {
                self.add_space_need(&mut need, &path_buf(src), target.as_ref().map(path_buf));
            }
            let needed = need.most.unsigned_abs();
            if needed <= free || self.control.is_cancelled() {
                return;
            }
            let asked = Instant::now();
            let prompt = LockedFilePrompt {
                file_name: dest_dir.display_name(),
                path: dest_dir.to_string_lossy(),
                error_message: String::new(),
                locking_processes: Vec::new(),
                shortage: Some(SpaceShortage { needed, free }),
            };
            let answer = self.control.ask_locked_file(prompt, self.owner_hwnd);
            self.paused_accum += asked.elapsed();
            match answer {
                LockedFileResolution::Retry => {}
                LockedFileResolution::Skip | LockedFileResolution::SkipAll => return,
                LockedFileResolution::Cancel => return self.control.request_cancel(),
            }
        }
    }

    /// Adds a file or folder in the order in which it will be copied. What cannot be read counts
    /// as nothing. Links are not followed.
    fn add_space_need(&mut self, need: &mut SpaceNeed, src: &Path, target: Option<PathBuf>) {
        let Ok(meta) = std::fs::symlink_metadata(src) else {
            return;
        };
        let existing = target.and_then(|t| Some((std::fs::symlink_metadata(&t).ok()?, t)));
        if !meta.is_dir() {
            let replaced = existing.filter(|(m, _)| m.is_file()).map(|(m, _)| m.len());
            need.add_file(meta.len(), replaced.unwrap_or(0));
            return;
        }
        let merged = existing.filter(|(m, _)| m.is_dir()).map(|(_, t)| t);
        let Ok(children) = std::fs::read_dir(src) else {
            return;
        };
        for child in children.flatten() {
            if self.wait_pause_or_cancel() {
                return;
            }
            let target = merged.as_ref().map(|t| t.join(child.file_name()));
            self.add_space_need(need, &child.path(), target);
        }
    }

    /// Checks the item being copied or moved again, because a question can stay open for a long
    /// time. Says nothing about the content of a folder.
    fn refuse_replaced_source(
        &self,
        src: &WidePath,
    ) -> Option<(ItemStatus, Option<WidePath>, Option<String>)> {
        let (item, expected) = self.expected_source.as_ref()?;
        if item != src {
            return None;
        }
        let status = check_item_identity(src, *expected).err()?;
        let why = match status {
            ITEM_REPLACED => "it was replaced while a question was open".to_string(),
            ITEM_MISSING => "it is no longer there".to_string(),
            ItemStatus::Failed(code) => format_win32_error(code as u32),
            _ => "it could not be checked".to_string(),
        };
        let detail = format!("Left out '{}': {why}.", src.display_name());
        Some((status, None, Some(detail)))
    }

    fn is_dest_to_find(&self, dir: &WidePath) -> bool {
        self.dest_to_find.as_ref().is_some_and(|dest| {
            ResolvedEntry::open(dir).is_some_and(|entry| entry.is_same_object(dest))
        })
    }

    /// Refuses a Replace that would lose data because `src` is `target` under another name.
    /// `refuse_unknown` is for a source that is deleted afterwards and has no identity of its own.
    /// With one, `delete_copied_source` catches a source that the Replace overwrote.
    fn refuse_self_replace(
        src: &WidePath,
        target: &WidePath,
        refuse_unknown: bool,
    ) -> Option<(ItemStatus, String)> {
        let message = match compare_entries(src, target) {
            SameEntry::Same => format!(
                "Source and destination '{}' are the same item.",
                src.display_name()
            ),
            SameEntry::Unknown if refuse_unknown => format!(
                "Could not verify that source and destination '{}' are different items.",
                src.display_name()
            ),
            _ => return None,
        };
        Some((ItemStatus::Failed(ERROR_ALREADY_EXISTS.0 as i32), message))
    }

    /// Deletes a source that was copied, unless it is no longer what was copied: the path may name
    /// another file by now, for example if the commit replaced it under another name that was not
    /// recognized, or the file may have been written to since. The check and the delete use one
    /// handle that keeps writers out, so nothing can change in between.
    fn delete_copied_source(&self, src: &WidePath) -> std::result::Result<(), DeleteRefused> {
        const UNVERIFIED: &str = "could not verify that it is still the file that was copied";
        if let Some(why) = self.keep_source {
            return Err(DeleteRefused::Keep(why));
        }
        let ext = src.to_extended_wide_z();
        let open = |access: u32| unsafe {
            CreateFileW(
                PCWSTR(ext.as_ptr()),
                access,
                FILE_SHARE_READ | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        };
        let access = DELETE.0 | FILE_READ_ATTRIBUTES.0;
        // Clearing the read-only attribute may be needed, but may also be forbidden.
        let opened = open(access | FILE_WRITE_ATTRIBUTES.0).or_else(|e| {
            if win32_error(&e) == ERROR_ACCESS_DENIED {
                open(access)
            } else {
                Err(e)
            }
        });
        let source = match opened {
            Ok(h) => HandleGuard(h),
            Err(e) if matches!(win32_error(&e), ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) => {
                return Err(DeleteRefused::Keep(UNVERIFIED));
            }
            Err(e) => return Err(DeleteRefused::Os(e.code().0)),
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        let known = unsafe { GetFileInformationByHandle(source.0, &mut info) }.is_ok();
        let now = stamp_from_info(&info);
        match self.copied_src {
            Some(copied) if known && copied == now => {}
            Some(copied) if known && copied.identity == now.identity => {
                return Err(DeleteRefused::Keep(
                    "it was changed while it was being moved",
                ));
            }
            _ => return Err(DeleteRefused::Keep(UNVERIFIED)),
        }
        #[cfg(test)]
        if let Some(hook) = self.control.before_delete.lock().unwrap().take() {
            hook();
        }
        self.delete_open_file(source.0, info.dwFileAttributes)
            .map_err(|e| DeleteRefused::Os(e.code().0))
    }

    /// The read-only attribute is only gone afterwards if the file is.
    fn delete_open_file(&self, h: HANDLE, attrs: u32) -> windows::core::Result<()> {
        #[cfg(test)]
        let modern = !self.control.no_modern_delete.load(Ordering::Acquire);
        #[cfg(not(test))]
        let modern = true;
        if modern {
            let how = FILE_DISPOSITION_INFO_EX {
                Flags: FILE_DISPOSITION_INFO_EX_FLAGS(
                    FILE_DISPOSITION_FLAG_DELETE.0
                        | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS.0
                        | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE.0,
                ),
            };
            if set_file_info(h, FileDispositionInfoEx, &how).is_ok() {
                return Ok(());
            }
        }
        // FAT and many shares know only the older request, which DeleteFileW falls back to as well.
        // It refuses read-only files.
        let set_attrs = |attrs: u32| {
            let info = FILE_BASIC_INFO {
                FileAttributes: if attrs == 0 {
                    FILE_ATTRIBUTE_NORMAL.0
                } else {
                    attrs
                },
                ..Default::default()
            };
            set_file_info(h, FileBasicInfo, &info)
        };
        let read_only = (attrs & FILE_ATTRIBUTE_READONLY.0) != 0;
        if read_only {
            set_attrs(attrs & !FILE_ATTRIBUTE_READONLY.0)?;
        }
        let deleted = set_file_info(
            h,
            FileDispositionInfo,
            &FILE_DISPOSITION_INFO { DeleteFile: true },
        );
        if deleted.is_err() && read_only {
            let _ = set_attrs(attrs);
        }
        deleted
    }

    /// Writes a finished copy to the disk when its source is on another volume and gets deleted.
    fn flush_copy(&mut self, copy: HANDLE) {
        if !self.flush_copies {
            return;
        }
        #[cfg(test)]
        self.control.flushes.fetch_add(1, Ordering::AcqRel);
        let result = unsafe { FlushFileBuffers(copy) };
        #[cfg(test)]
        let result = if self.control.fail_flush.load(Ordering::Acquire) {
            Err(windows::Win32::Foundation::ERROR_WRITE_FAULT.into())
        } else {
            result
        };
        if let Err(e) = result {
            let error = WIN32_ERROR((e.code().0 as u32) & 0xFFFF);
            // Some network file systems have no flush.
            if error != ERROR_INVALID_FUNCTION && error != ERROR_NOT_SUPPORTED {
                self.keep_source = Some("the copy could not be written to the disk completely");
            }
        }
    }

    fn commit_flags(&self) -> MOVE_FILE_FLAGS {
        if self.flush_copies {
            MOVEFILE_WRITE_THROUGH
        } else {
            MOVE_FILE_FLAGS(0)
        }
    }

    fn scan_entry(&mut self, path: &WidePath, attrs: u32) -> std::result::Result<(), ScanError> {
        if self.wait_pause_or_cancel() {
            return Err(ScanError::Os(0x800704C7u32 as i32));
        }
        let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
        let is_surrogate = is_name_surrogate_path(path, attrs);
        if is_dir && !is_surrogate {
            if self.is_dest_to_find(path) {
                return Err(ScanError::DestinationInside);
            }
            let before = (self.files_total, self.bytes_total);
            self.files_total += 1;
            let star = [b'*' as u16];
            let pat = path.join_child(&star).to_extended_wide_z();
            let mut find = WIN32_FIND_DATAW::default();
            let h = unsafe {
                FindFirstFileExW(
                    PCWSTR(pat.as_ptr()),
                    FindExInfoBasic,
                    &mut find as *mut _ as *mut _,
                    FindExSearchNameMatch,
                    None,
                    FIND_FIRST_EX_LARGE_FETCH,
                )
            };
            let handle = match h {
                Ok(h) if !h.is_invalid() => h,
                Ok(_) => return Ok(()),
                Err(e) => return Err(ScanError::Os(e.code().0)),
            };
            let _fg = FindGuard(handle);
            loop {
                if self.wait_pause_or_cancel() {
                    return Err(ScanError::Os(0x800704C7u32 as i32));
                }
                let name = find_entry_name(&find);
                if !is_dot_or_dotdot(&name) {
                    let child = path.join_child(&name);
                    let child_is_surrogate =
                        (find.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
                            && is_name_surrogate_reparse(find.dwReserved0);
                    if (find.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0
                        && !child_is_surrogate
                    {
                        self.depth += 1;
                        self.max_depth = self.max_depth.max(self.depth);
                        let scanned = self.scan_entry(&child, find.dwFileAttributes);
                        self.depth -= 1;
                        scanned?;
                    } else {
                        let sz = ((find.nFileSizeHigh as u64) << 32) | (find.nFileSizeLow as u64);
                        self.files_total += 1;
                        self.bytes_total += sz;
                    }
                }
                if self.last_publish.elapsed() >= PROGRESS_PUBLISH_INTERVAL {
                    let disp = path.display_name();
                    self.publish_progress(TransferPhase::Scanning, &disp, 0, 0, false);
                }
                if unsafe { FindNextFileW(handle, &mut find) }.is_err() {
                    let err = unsafe { GetLastError() };
                    if err != ERROR_NO_MORE_FILES {
                        return Err(ScanError::Os(err.0 as i32));
                    }
                    break;
                }
            }
            if self.can_rename && self.depth > 0 {
                let counted = (self.files_total - before.0, self.bytes_total - before.1);
                self.scanned_folders.insert(path.clone(), counted);
            }
            Ok(())
        } else {
            let (sz, _) = query_file_meta(path);
            self.files_total += 1;
            self.bytes_total += sz;
            Ok(())
        }
    }

    /// Copies with `CopyFile2`, which keeps named streams, attributes, encryption and sparseness.
    /// `Unsupported` leaves nothing behind and asks for `stage_plain` instead.
    fn stage_with_copyfile2(
        &mut self,
        src_ext: &[u16],
        dest_dir: &WidePath,
        name: &str,
        source: &SourceInfo,
    ) -> Staged {
        #[cfg(test)]
        if self.control.force_plain_copy.load(Ordering::Acquire) {
            return Staged::Unsupported;
        }
        self.publish_progress(TransferPhase::Transferring, name, 0, source.size, true);
        let bytes_before = self.bytes_done;
        // Asked again because a cloud file can go online-only while a conflict question is open.
        let mut sparse = wants_sparse_copy(source.attrs)
            && wants_sparse_copy(unsafe { GetFileAttributesW(PCWSTR(src_ext.as_ptr())) });
        for _ in 0..64 {
            let stage = next_staging_path(dest_dir);
            let stage_ext = stage.to_extended_wide_z();
            // The destination may be unable to encrypt; the copy is then readable, as it always was
            // before CopyFile2 was used.
            let mut flags = COPY_FILE_FAIL_IF_EXISTS | COPY_FILE_ALLOW_DECRYPTED_DESTINATION;
            if sparse {
                flags |= COPY_FILE_ENABLE_SPARSE_COPY;
            }
            #[cfg(test)]
            if self.control.drop_streams.load(Ordering::Acquire) {
                flags |= windows::Win32::Storage::FileSystem::COPY_FILE_SKIP_ALTERNATE_STREAMS;
            }
            let mut watch = CopyWatch {
                ctx: self,
                name,
                source,
                created_stage: false,
                stop: None,
            };
            let params = COPYFILE2_EXTENDED_PARAMETERS {
                dwSize: std::mem::size_of::<COPYFILE2_EXTENDED_PARAMETERS>() as u32,
                dwCopyFlags: flags,
                pfCancel: std::ptr::null_mut(),
                pProgressRoutine: Some(copyfile2_progress),
                pvCallbackContext: (&raw mut watch).cast(),
            };
            let copied = unsafe {
                CopyFile2(
                    PCWSTR(src_ext.as_ptr()),
                    PCWSTR(stage_ext.as_ptr()),
                    Some(&params),
                )
            };
            let CopyWatch {
                created_stage,
                stop,
                ..
            } = watch;
            // Without a callback nothing proves which file was read.
            if copied.is_ok() && created_stage && stop.is_none() {
                self.bytes_done = bytes_before + source.size;
                return Staged::Done(stage);
            }
            if created_stage || copied.is_ok() {
                discard_staging_file(&stage_ext);
            }
            if stop == Some(CopyStop::Cancelled) {
                return Staged::Stopped(ItemStatus::Cancelled);
            }
            self.bytes_done = bytes_before;
            let code = copied.err().map_or(0, |e| e.code().0);
            match WIN32_ERROR((code as u32) & 0xFFFF) {
                _ if stop.is_some() => return Staged::Unsupported,
                ERROR_FILE_EXISTS | ERROR_ALREADY_EXISTS => {}
                ERROR_DISK_FULL | ERROR_HANDLE_DISK_FULL => {
                    return Staged::Stopped(ItemStatus::Failed(code));
                }
                // Older Windows versions and some destinations reject sparse copies.
                _ if sparse => sparse = false,
                _ => return Staged::Unsupported,
            }
        }
        Staged::Unsupported
    }

    /// Copies only the main stream, from the handle that was opened first. For sources and
    /// destinations that `CopyFile2` cannot handle.
    fn stage_plain(
        &mut self,
        src_h: HANDLE,
        dest_dir: &WidePath,
        name: &str,
        source: &SourceInfo,
    ) -> Staged {
        let file_size = source.size;
        // Stage bytes into an exclusively created temp file beside the destination.
        let (staging_path, staging_guard) = match create_staging_file(dest_dir) {
            Ok(pair) => pair,
            Err(code) => return Staged::Stopped(ItemStatus::Failed(code)),
        };
        let staging_ext = staging_path.to_extended_wide_z();

        let mut aborted_or_err: Option<ItemStatus> = None;
        let mut cur_written = 0u64;

        {
            let dst_guard = staging_guard;

            if file_size > 0
                && unsafe { SetFilePointerEx(dst_guard.0, file_size as i64, None, FILE_BEGIN) }
                    .is_ok()
            {
                if let Err(e) = unsafe { SetEndOfFile(dst_guard.0) } {
                    let we = (e.code().0 as u32) & 0xFFFF;
                    if we == 112 || we == 39 {
                        aborted_or_err = Some(ItemStatus::Failed(e.code().0));
                    }
                }
                let _ = unsafe { SetFilePointerEx(dst_guard.0, 0, None, FILE_BEGIN) };
            }

            if aborted_or_err.is_none() {
                self.publish_progress(TransferPhase::Transferring, name, 0, file_size, true);

                loop {
                    if self.wait_pause_or_cancel() {
                        aborted_or_err = Some(ItemStatus::Cancelled);
                        break;
                    }
                    let mut n_read = 0u32;
                    let read_res =
                        unsafe { ReadFile(src_h, Some(&mut self.buf), Some(&mut n_read), None) };
                    if let Err(e) = read_res {
                        aborted_or_err = Some(ItemStatus::Failed(e.code().0));
                        break;
                    }
                    if n_read == 0 {
                        break;
                    }

                    let mut off = 0usize;
                    let total_chunk = n_read as usize;
                    while off < total_chunk {
                        if self.wait_pause_or_cancel() {
                            aborted_or_err = Some(ItemStatus::Cancelled);
                            break;
                        }
                        let mut n_written = 0u32;
                        let write_res = unsafe {
                            WriteFile(
                                dst_guard.0,
                                Some(&self.buf[off..total_chunk]),
                                Some(&mut n_written),
                                None,
                            )
                        };
                        if let Err(e) = write_res {
                            aborted_or_err = Some(ItemStatus::Failed(e.code().0));
                            break;
                        }
                        if n_written == 0 {
                            aborted_or_err = Some(ItemStatus::Failed(29));
                            break;
                        }
                        off += n_written as usize;
                        cur_written += n_written as u64;
                        self.bytes_done += n_written as u64;
                        self.publish_progress(
                            TransferPhase::Transferring,
                            name,
                            cur_written,
                            file_size,
                            false,
                        );
                    }
                    if aborted_or_err.is_some() {
                        break;
                    }
                }
            }

            // If the source shrank while copying, truncate the pre-allocated staging file so we
            // never commit trailing zero-filled garbage.
            if aborted_or_err.is_none() && cur_written < file_size {
                let trunc_ok = unsafe {
                    SetFilePointerEx(dst_guard.0, cur_written as i64, None, FILE_BEGIN).is_ok()
                        && SetEndOfFile(dst_guard.0).is_ok()
                };
                if !trunc_ok {
                    let code = unsafe { GetLastError() }.0.max(29) as i32;
                    aborted_or_err = Some(ItemStatus::Failed(code));
                }
            }

            if aborted_or_err.is_none()
                && let Some([created, accessed, written]) = &source.times
            {
                let _ = unsafe {
                    SetFileTime(dst_guard.0, Some(created), Some(accessed), Some(written))
                };
            }
            if aborted_or_err.is_none() {
                self.flush_copy(dst_guard.0);
            }
        }
        if let Some(status) = aborted_or_err {
            discard_staging_file(&staging_ext);
            return Staged::Stopped(status);
        }
        Staged::Done(staging_path)
    }

    fn copy_single_file(
        &mut self,
        src: &WidePath,
        dest_dir: &WidePath,
        dest_file_initial: &WidePath,
        move_cleanup: bool,
        rename: bool,
    ) -> (ItemStatus, Option<WidePath>, Option<String>) {
        if self.wait_pause_or_cancel() {
            return (ItemStatus::Cancelled, None, None);
        }

        // Open source and read metadata BEFORE mutating or deleting anything at destination.
        let src_ext = src.to_extended_wide_z();
        let src_attrs = unsafe { GetFileAttributesW(PCWSTR(src_ext.as_ptr())) };
        if src_attrs == INVALID_FILE_ATTRIBUTES {
            let code = unsafe { GetLastError() }.0.max(2) as i32;
            return (ItemStatus::Failed(code), None, None);
        }
        if is_name_surrogate_path(src, src_attrs) || (src_attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
            return (
                REFUSED,
                None,
                Some(format!(
                    "Cannot copy reparse point or directory '{}' as a file.",
                    src.display_name()
                )),
            );
        }

        let src_h = loop {
            if self.wait_pause_or_cancel() {
                return (ItemStatus::Cancelled, None, None);
            }
            let src_handle = unsafe {
                CreateFileW(
                    PCWSTR(src_ext.as_ptr()),
                    FILE_GENERIC_READ.0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_SEQUENTIAL_SCAN | FILE_FLAG_OPEN_REPARSE_POINT,
                    None,
                )
            };
            match src_handle {
                Ok(h) if !h.is_invalid() => break HandleGuard(h),
                Ok(_) => return (ItemStatus::Failed(2), None, None),
                Err(e) => {
                    let code = e.code().0;
                    if let Some(choice) = self.ask_retry_if_locked(src, code) {
                        match choice {
                            LockedFileResolution::Retry => continue,
                            LockedFileResolution::Skip | LockedFileResolution::SkipAll => {
                                return (ItemStatus::Skipped, None, None);
                            }
                            LockedFileResolution::Cancel => {
                                return (ItemStatus::Cancelled, None, None);
                            }
                        }
                    }
                    return (
                        ItemStatus::Failed(code),
                        None,
                        Some(format!(
                            "Could not open '{}': {}",
                            src.display_name(),
                            format_win32_error(code as u32)
                        )),
                    );
                }
            }
        };

        self.copied_src = handle_stamp(src_h.0);
        let refuse_unknown = move_cleanup && self.copied_src.is_none();
        let mut file_size_i64 = 0i64;
        if unsafe { GetFileSizeEx(src_h.0, &mut file_size_i64) }.is_err() {
            return (
                ItemStatus::Failed(unsafe { GetLastError() }.0 as i32),
                None,
                None,
            );
        }
        let file_size = file_size_i64.max(0) as u64;

        let mut ft_create = FILETIME::default();
        let mut ft_access = FILETIME::default();
        let mut ft_write = FILETIME::default();
        let has_times = unsafe {
            GetFileTime(
                src_h.0,
                Some(&mut ft_create),
                Some(&mut ft_access),
                Some(&mut ft_write),
            )
        }
        .is_ok();
        let src_mtime_u64 = if has_times {
            ((ft_write.dwHighDateTime as u64) << 32) | (ft_write.dwLowDateTime as u64)
        } else {
            0
        };

        let name = src.display_name();
        let mut target = if rename {
            suggest_unique_copy_name(dest_dir, &name, false)
        } else {
            dest_file_initial.clone()
        };
        let mut keep_both_mode = rename;
        let mut replace_mode = false;
        let mut expected_dst_id: Option<FileIdentity> = None;

        if !rename && path_exists_any(&target) {
            let tgt_ext = target.to_extended_wide_z();
            let tgt_attrs = unsafe { GetFileAttributesW(PCWSTR(tgt_ext.as_ptr())) };
            let tgt_is_dir = tgt_attrs != INVALID_FILE_ATTRIBUTES
                && (tgt_attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
            let dst_id_at_prompt = if !tgt_is_dir {
                capture_file_identity(&target)
            } else {
                None
            };

            match self.resolve_conflict_with_meta(src, &target, file_size, src_mtime_u64, false) {
                ConflictResolution::Replace => {
                    if tgt_is_dir {
                        return (
                            REFUSED,
                            None,
                            Some(format!(
                                "Cannot replace directory '{}' with a file.",
                                target.display_name()
                            )),
                        );
                    }
                    if dst_id_at_prompt.is_none() {
                        return (
                            REFUSED,
                            None,
                            Some(format!(
                                "Could not capture destination identity for '{}'.",
                                target.display_name()
                            )),
                        );
                    }
                    if let Some((st, why)) = Self::refuse_self_replace(src, &target, refuse_unknown)
                    {
                        return (st, None, Some(why));
                    }
                    replace_mode = true;
                    expected_dst_id = dst_id_at_prompt;
                }
                ConflictResolution::Skip => {
                    self.files_done += 1;
                    self.bytes_done += file_size;
                    self.publish_progress(
                        TransferPhase::Transferring,
                        &name,
                        file_size,
                        file_size,
                        true,
                    );
                    return (ItemStatus::Skipped, None, None);
                }
                ConflictResolution::KeepBoth => {
                    keep_both_mode = true;
                    target = suggest_unique_copy_name(dest_dir, &name, false);
                }
                ConflictResolution::Cancel => return (ItemStatus::Cancelled, None, None),
            }
        }

        // Stage the copy in a temp file beside the destination.
        let source = SourceInfo {
            size: file_size,
            attrs: src_attrs,
            times: has_times.then_some([ft_create, ft_access, ft_write]),
        };
        // A question may have been open for long, and the copy goes by path.
        if let Some(refused) = self.refuse_replaced_source(src) {
            return refused;
        }
        self.copied_src = handle_stamp(src_h.0);
        self.keep_source = None;
        let mut staged = self.stage_with_copyfile2(&src_ext, dest_dir, &name, &source);
        let plain_copy = matches!(staged, Staged::Unsupported);
        if plain_copy {
            self.keep_source = None;
            staged = self.stage_plain(src_h.0, dest_dir, &name, &source);
        }
        if move_cleanup
            && let Staged::Done(stage) = &staged
            && streams_are_missing(src_h.0, &stage.to_extended_wide_z())
        {
            self.keep_source = Some("its additional data streams could not be copied");
        }
        drop(src_h);
        let staging_ext = match staged {
            Staged::Done(path) => path.to_extended_wide_z(),
            Staged::Stopped(status) => return (status, None, None),
            Staged::Unsupported => {
                return (ItemStatus::Failed(ERROR_NOT_SUPPORTED.0 as i32), None, None);
            }
        };

        #[cfg(test)]
        self.pause_before_commit_requested();

        if self.wait_pause_or_cancel() {
            discard_staging_file(&staging_ext);
            return (ItemStatus::Cancelled, None, None);
        }

        let commit_flags = self.commit_flags();
        let mut final_target = target;
        let mut final_target_ext = final_target.to_extended_wide_z();

        if replace_mode {
            loop {
                match commit_replace_file(
                    &staging_ext,
                    &final_target,
                    &final_target_ext,
                    expected_dst_id,
                    commit_flags,
                ) {
                    Ok(()) => break,
                    Err((st, detail)) => {
                        if let ItemStatus::Failed(code) = st
                            && let Some(choice) = self.ask_retry_if_locked(&final_target, code)
                        {
                            match choice {
                                LockedFileResolution::Retry => continue,
                                LockedFileResolution::Skip | LockedFileResolution::SkipAll => {
                                    discard_staging_file(&staging_ext);
                                    self.files_done += 1;
                                    return (ItemStatus::Skipped, None, None);
                                }
                                LockedFileResolution::Cancel => {
                                    discard_staging_file(&staging_ext);
                                    return (ItemStatus::Cancelled, None, None);
                                }
                            }
                        }
                        discard_staging_file(&staging_ext);
                        return (st, None, detail);
                    }
                }
            }
        } else if keep_both_mode {
            match move_unique_keep_both(
                &staging_ext,
                dest_dir,
                &name,
                false,
                Some(final_target),
                commit_flags,
            ) {
                Ok(committed) => {
                    final_target = committed;
                    final_target_ext = final_target.to_extended_wide_z();
                }
                Err(code) => {
                    discard_staging_file(&staging_ext);
                    return (ItemStatus::Failed(code), None, None);
                }
            }
        } else {
            match unsafe {
                MoveFileExW(
                    PCWSTR(staging_ext.as_ptr()),
                    PCWSTR(final_target_ext.as_ptr()),
                    commit_flags,
                )
            } {
                Ok(()) => {}
                Err(e) => {
                    let we = WIN32_ERROR((e.code().0 as u32) & 0xFFFF);
                    if we == ERROR_ALREADY_EXISTS || we == ERROR_FILE_EXISTS {
                        let tgt_attrs =
                            unsafe { GetFileAttributesW(PCWSTR(final_target_ext.as_ptr())) };
                        let tgt_is_dir = tgt_attrs != INVALID_FILE_ATTRIBUTES
                            && (tgt_attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                        let dst_id_at_prompt = if !tgt_is_dir {
                            capture_file_identity(&final_target)
                        } else {
                            None
                        };
                        match self.resolve_conflict_with_meta(
                            src,
                            &final_target,
                            file_size,
                            src_mtime_u64,
                            false,
                        ) {
                            ConflictResolution::Skip => {
                                discard_staging_file(&staging_ext);
                                self.files_done += 1;
                                self.publish_progress(
                                    TransferPhase::Transferring,
                                    &name,
                                    file_size,
                                    file_size,
                                    true,
                                );
                                return (ItemStatus::Skipped, None, None);
                            }
                            ConflictResolution::Cancel => {
                                discard_staging_file(&staging_ext);
                                return (ItemStatus::Cancelled, None, None);
                            }
                            ConflictResolution::KeepBoth => {
                                match move_unique_keep_both(
                                    &staging_ext,
                                    dest_dir,
                                    &name,
                                    false,
                                    None,
                                    commit_flags,
                                ) {
                                    Ok(committed) => {
                                        final_target = committed;
                                        final_target_ext = final_target.to_extended_wide_z();
                                    }
                                    Err(code) => {
                                        discard_staging_file(&staging_ext);
                                        return (ItemStatus::Failed(code), None, None);
                                    }
                                }
                            }
                            ConflictResolution::Replace => {
                                if let Some((st, why)) =
                                    Self::refuse_self_replace(src, &final_target, refuse_unknown)
                                {
                                    discard_staging_file(&staging_ext);
                                    return (st, None, Some(why));
                                }
                                if let Err((st, detail)) = commit_replace_file(
                                    &staging_ext,
                                    &final_target,
                                    &final_target_ext,
                                    dst_id_at_prompt,
                                    commit_flags,
                                ) {
                                    discard_staging_file(&staging_ext);
                                    return (st, None, detail);
                                }
                            }
                        }
                    } else {
                        discard_staging_file(&staging_ext);
                        return (ItemStatus::Failed(e.code().0), None, None);
                    }
                }
            }
        }

        if plain_copy {
            apply_preserved_attrs(&final_target_ext, src_attrs);
        }

        self.files_done += 1;
        self.publish_progress(
            TransferPhase::Transferring,
            &name,
            file_size,
            file_size,
            true,
        );
        (ItemStatus::Completed, Some(final_target), None)
    }

    /// Moves an item within its volume without replacing anything. `None` when it has to be moved
    /// the long way: something with that name exists, the volumes differ, or a folder cannot be
    /// renamed as a whole, for example because a file in it is open.
    fn move_by_rename(
        &mut self,
        src: &WidePath,
        dst: &WidePath,
        is_real_dir: bool,
    ) -> Option<(ItemStatus, Option<WidePath>, Option<String>)> {
        #[cfg(test)]
        if self.control.other_volume.load(Ordering::Acquire) {
            self.can_rename = false;
            return None;
        }
        #[cfg(test)]
        if self.pause_before_commit_requested() && self.wait_pause_or_cancel() {
            return Some((ItemStatus::Cancelled, None, None));
        }
        let counted = self.scanned_folders.get(src).copied();
        let (files, bytes) = counted.unwrap_or_else(|| (1, query_file_meta(src).0));
        let src_ext = src.to_extended_wide_z();
        let dst_ext = dst.to_extended_wide_z();
        loop {
            // Acts on a junction or symlink itself, never on what it points at.
            let Err(e) = (unsafe {
                MoveFileExW(
                    PCWSTR(src_ext.as_ptr()),
                    PCWSTR(dst_ext.as_ptr()),
                    MOVE_FILE_FLAGS(0),
                )
            }) else {
                self.files_done += files;
                self.bytes_done += bytes;
                let name = src.display_name();
                self.publish_progress(TransferPhase::Transferring, &name, bytes, bytes, false);
                return Some((ItemStatus::Completed, Some(dst.clone()), None));
            };
            let code = e.code().0;
            let error = WIN32_ERROR((code as u32) & 0xFFFF);
            if error.0 == ERROR_NOT_SAME_DEVICE_CODE {
                self.can_rename = false;
                return None;
            }
            if is_real_dir || error == ERROR_ALREADY_EXISTS || error == ERROR_FILE_EXISTS {
                return None;
            }
            let status = match self.ask_retry_if_locked(src, code) {
                Some(LockedFileResolution::Retry) => continue,
                Some(LockedFileResolution::Skip | LockedFileResolution::SkipAll) => {
                    ItemStatus::Skipped
                }
                Some(LockedFileResolution::Cancel) => ItemStatus::Cancelled,
                None => {
                    let why = format!(
                        "Could not move '{}': {}",
                        src.display_name(),
                        format_win32_error(code as u32)
                    );
                    return Some((ItemStatus::Failed(code), None, Some(why)));
                }
            };
            return Some((status, None, None));
        }
    }

    /// Lets a test act right before an item gets its final name.
    #[cfg(test)]
    fn pause_before_commit_requested(&self) -> bool {
        let requested = self
            .control
            .pause_before_commit
            .swap(false, Ordering::AcqRel);
        if requested {
            self.control.set_paused(true);
        }
        requested
    }

    fn copy_entry_recursive(
        &mut self,
        src: &WidePath,
        dest_dir: &WidePath,
        is_top_level: bool,
        move_cleanup: bool,
        top_level_replace_approved: bool,
    ) -> (ItemStatus, Option<WidePath>, Option<String>) {
        if self.wait_pause_or_cancel() {
            return (ItemStatus::Cancelled, None, None);
        }
        let src_ext = src.to_extended_wide_z();
        let attrs = unsafe { GetFileAttributesW(PCWSTR(src_ext.as_ptr())) };
        if attrs == INVALID_FILE_ATTRIBUTES {
            let code = unsafe { GetLastError() }.0.max(2) as i32;
            return (ItemStatus::Failed(code), None, None);
        }

        let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
        let is_surrogate = is_name_surrogate_path(src, attrs);

        let too_deep = self.depth_limit.is_some_and(|limit| self.depth > limit);
        if is_dir && !is_surrogate && (too_deep || self.is_dest_to_find(src)) {
            return (INTO_ITSELF, None, Some(into_itself_message(src)));
        }

        let default_dst = match &self.exact_target {
            Some(target) if is_top_level => target.clone(),
            _ => dest_dir.join_child(src.file_name_u16()),
        };

        if self.can_rename
            && !is_top_level
            && let Some(done) = self.move_by_rename(src, &default_dst, is_dir && !is_surrogate)
        {
            return done;
        }

        if is_surrogate {
            return (
                REFUSED,
                None,
                Some(format!(
                    "Refused to {} reparse point '{}' without native move.",
                    if move_cleanup { "move" } else { "copy" },
                    src.display_name()
                )),
            );
        }

        if !is_dir {
            // Only the copied item itself gets a new name, never the files inside it.
            let rename = is_top_level && self.rename_on_collision;
            let (status, dst_opt, detail) =
                self.copy_single_file(src, dest_dir, &default_dst, move_cleanup, rename);
            if move_cleanup && status == ItemStatus::Completed {
                // Until the source is gone. If it stays, the item is not reported as completed.
                self.in_both_places = true;
                loop {
                    match self.delete_copied_source(src) {
                        Ok(()) => break,
                        Err(DeleteRefused::Keep(why)) => {
                            return (
                                ItemStatus::Failed(ERROR_FILE_INVALID.0 as i32),
                                None,
                                Some(format!(
                                    "Copied '{}', but kept the source: {why}.",
                                    src.display_name()
                                )),
                            );
                        }
                        Err(DeleteRefused::Os(code)) => {
                            if let Some(choice) = self.ask_retry_if_locked(src, code) {
                                match choice {
                                    LockedFileResolution::Retry => continue,
                                    LockedFileResolution::Skip | LockedFileResolution::SkipAll => {
                                        return (ItemStatus::Skipped, None, None);
                                    }
                                    LockedFileResolution::Cancel => {
                                        return (ItemStatus::Cancelled, None, None);
                                    }
                                }
                            }
                            return (
                                ItemStatus::Failed(code),
                                None,
                                Some(format!(
                                    "Copied to destination, but could not remove source '{}': {}",
                                    src.display_name(),
                                    format_win32_error(code as u32)
                                )),
                            );
                        }
                    }
                }
            }
            return (status, dst_opt, detail);
        }

        let name = src.display_name();
        let mut target_dir = if is_top_level && self.rename_on_collision {
            suggest_unique_copy_name(dest_dir, &name, true)
        } else {
            default_dst
        };
        let mut target_ext = target_dir.to_extended_wide_z();
        let mut merging = false;
        let mut created_ok = unsafe { CreateDirectoryW(PCWSTR(target_ext.as_ptr()), None) }.is_ok();
        if !created_ok {
            let code = unsafe { GetLastError() }.0 as i32;
            let tgt_attrs = unsafe { GetFileAttributesW(PCWSTR(target_ext.as_ptr())) };
            let tgt_exists = tgt_attrs != INVALID_FILE_ATTRIBUTES;
            let tgt_is_dir = tgt_exists && (tgt_attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
            let tgt_is_surrogate = tgt_exists && is_name_surrogate_path(&target_dir, tgt_attrs);

            if tgt_exists && !tgt_is_dir {
                return (
                    ItemStatus::Failed(ERROR_ALREADY_EXISTS.0 as i32),
                    None,
                    Some(format!(
                        "Cannot replace file '{}' with a directory.",
                        target_dir.display_name()
                    )),
                );
            }
            if tgt_is_dir && tgt_is_surrogate {
                return (
                    REFUSED,
                    None,
                    Some(format!(
                        "Destination '{}' is a reparse point.",
                        target_dir.display_name()
                    )),
                );
            }
            if tgt_is_dir
                && !(is_top_level && self.rename_on_collision)
                && compare_entries(src, &target_dir) == SameEntry::Same
            {
                return (
                    ItemStatus::Failed(ERROR_ALREADY_EXISTS.0 as i32),
                    None,
                    Some(format!("Cannot merge folder '{name}' with itself.")),
                );
            }
            if tgt_is_dir && is_top_level && self.rename_on_collision {
                for _ in 0..64 {
                    target_dir = suggest_unique_copy_name(dest_dir, &name, true);
                    target_ext = target_dir.to_extended_wide_z();
                    if unsafe { CreateDirectoryW(PCWSTR(target_ext.as_ptr()), None) }.is_ok() {
                        created_ok = true;
                        break;
                    }
                }
            } else if tgt_is_dir
                && !self.rename_on_collision
                && is_top_level
                && !top_level_replace_approved
            {
                let choice = self.resolve_conflict(src, &target_dir, true);
                if matches!(
                    choice,
                    ConflictResolution::Replace | ConflictResolution::KeepBoth
                ) && let Some(refused) = self.refuse_replaced_source(src)
                {
                    return refused;
                }
                match choice {
                    ConflictResolution::Replace => {
                        // Merge children with per-file conflict handling without deleting existing dir.
                        created_ok = true;
                        merging = true;
                        self.merged_into_existing = true;
                    }
                    ConflictResolution::KeepBoth => {
                        for _ in 0..64 {
                            target_dir = suggest_unique_copy_name(dest_dir, &name, true);
                            target_ext = target_dir.to_extended_wide_z();
                            if unsafe { CreateDirectoryW(PCWSTR(target_ext.as_ptr()), None) }
                                .is_ok()
                            {
                                created_ok = true;
                                break;
                            }
                        }
                    }
                    ConflictResolution::Skip => {
                        self.files_done += 1;
                        self.publish_progress(TransferPhase::Transferring, &name, 0, 0, true);
                        return (ItemStatus::Skipped, None, None);
                    }
                    ConflictResolution::Cancel => {
                        return (ItemStatus::Cancelled, None, None);
                    }
                }
            } else if tgt_is_dir {
                created_ok = true;
                merging = true;
                self.merged_into_existing |= is_top_level;
            }

            if !created_ok {
                return (ItemStatus::Failed(code), None, None);
            }
        }
        // The new folder is there, and the source stays until all children are moved.
        self.in_both_places |= move_cleanup;

        let star = [b'*' as u16];
        let pat = src.join_child(&star).to_extended_wide_z();
        let mut find = WIN32_FIND_DATAW::default();
        let handle = match unsafe {
            FindFirstFileExW(
                PCWSTR(pat.as_ptr()),
                FindExInfoBasic,
                &mut find as *mut _ as *mut _,
                FindExSearchNameMatch,
                None,
                FIND_FIRST_EX_LARGE_FETCH,
            )
        } {
            Ok(h) if !h.is_invalid() => h,
            Ok(_) => {
                if move_cleanup {
                    strip_readonly(src);
                    if let Err(e) = unsafe { RemoveDirectoryW(PCWSTR(src_ext.as_ptr())) } {
                        let code = e.code().0;
                        return (
                            ItemStatus::Failed(code),
                            None,
                            Some(format!(
                                "Copied to destination, but could not remove source '{}': {}",
                                src.display_name(),
                                format_win32_error(code as u32)
                            )),
                        );
                    }
                }
                return (ItemStatus::Completed, Some(target_dir), None);
            }
            Err(e) => return (ItemStatus::Failed(e.code().0), None, None),
        };

        let mut all_children_completed = true;
        let mut first_failure: Option<ItemStatus> = None;
        let mut first_detail: Option<String> = None;

        {
            let _fg = FindGuard(handle);
            loop {
                if self.wait_pause_or_cancel() {
                    all_children_completed = false;
                    first_failure = Some(ItemStatus::Cancelled);
                    break;
                }
                let child_u16 = find_entry_name(&find);
                if !is_dot_or_dotdot(&child_u16) {
                    let child_src = src.join_child(&child_u16);
                    let known_problems = self.child_problems.total();
                    self.depth += 1;
                    let (st, _child_dst, child_detail) = self.copy_entry_recursive(
                        &child_src,
                        &target_dir,
                        false,
                        move_cleanup,
                        false,
                    );
                    self.depth -= 1;
                    self.note_child_status(st);
                    // A folder only repeats what is already listed for its content.
                    if self.child_problems.total() == known_problems {
                        self.child_problems
                            .add(&child_src, st, child_detail.clone());
                    }
                    match st {
                        ItemStatus::Completed => {}
                        ItemStatus::Skipped => {
                            all_children_completed = false;
                        }
                        ItemStatus::Cancelled => {
                            all_children_completed = false;
                            first_failure = Some(ItemStatus::Cancelled);
                            break;
                        }
                        other => {
                            all_children_completed = false;
                            if first_failure.is_none() {
                                first_failure = Some(other);
                            }
                            if first_detail.is_none() {
                                first_detail = child_detail;
                            }
                        }
                    }
                }
                if unsafe { FindNextFileW(handle, &mut find) }.is_err() {
                    let err = unsafe { GetLastError() };
                    if err != ERROR_NO_MORE_FILES {
                        all_children_completed = false;
                        self.note_child_status(ItemStatus::Failed(err.0 as i32));
                        self.child_problems
                            .add(src, ItemStatus::Failed(err.0 as i32), None);
                        if first_failure.is_none() {
                            first_failure = Some(ItemStatus::Failed(err.0 as i32));
                        }
                        if first_detail.is_none() {
                            first_detail = Some(format!(
                                "Directory enumeration failed in '{}': {}",
                                src.display_name(),
                                format_win32_error(err.0)
                            ));
                        }
                    }
                    break;
                }
            }
        }

        // Preserve directory modified time cleanly.
        if let Ok(src_dir_h) = unsafe {
            CreateFileW(
                PCWSTR(src_ext.as_ptr()),
                FILE_GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        } {
            let _sg = HandleGuard(src_dir_h);
            let mut c = FILETIME::default();
            let mut a = FILETIME::default();
            let mut w = FILETIME::default();
            if unsafe { GetFileTime(src_dir_h, Some(&mut c), Some(&mut a), Some(&mut w)) }.is_ok()
                && let Ok(dst_dir_h) = unsafe {
                    CreateFileW(
                        PCWSTR(target_ext.as_ptr()),
                        FILE_GENERIC_WRITE.0,
                        FILE_SHARE_READ | FILE_SHARE_WRITE,
                        None,
                        OPEN_EXISTING,
                        FILE_FLAG_BACKUP_SEMANTICS,
                        None,
                    )
                }
            {
                let _dg = HandleGuard(dst_dir_h);
                let _ = unsafe { SetFileTime(dst_dir_h, Some(&c), Some(&a), Some(&w)) };
            }
        }

        // A folder that was already there keeps its own attributes.
        if !merging {
            apply_preserved_attrs(&target_ext, attrs);
        }

        self.files_done += 1;
        if let Some(fail) = first_failure {
            return (fail, None, first_detail);
        }
        if !all_children_completed {
            return (ItemStatus::Skipped, None, first_detail);
        }
        if move_cleanup {
            loop {
                strip_readonly(src);
                match unsafe { RemoveDirectoryW(PCWSTR(src_ext.as_ptr())) } {
                    Ok(()) => break,
                    Err(e) => {
                        let code = e.code().0;
                        if let Some(choice) = self.ask_retry_if_locked(src, code) {
                            match choice {
                                LockedFileResolution::Retry => {
                                    if let Some(refused) = self.refuse_replaced_source(src) {
                                        return refused;
                                    }
                                    continue;
                                }
                                LockedFileResolution::Skip | LockedFileResolution::SkipAll => {
                                    return (ItemStatus::Skipped, None, None);
                                }
                                LockedFileResolution::Cancel => {
                                    return (ItemStatus::Cancelled, None, None);
                                }
                            }
                        }
                        return (
                            ItemStatus::Failed(code),
                            None,
                            Some(format!(
                                "Copied to destination, but could not remove source '{}': {}",
                                src.display_name(),
                                format_win32_error(code as u32)
                            )),
                        );
                    }
                }
            }
        }
        (ItemStatus::Completed, Some(target_dir), None)
    }
}

pub fn execute_native_transfer(req: &WriteRequest, control: &Arc<TransferControl>) -> WriteResult {
    let mut affected = Vec::new();
    let mut affected_seen = std::collections::HashSet::new();
    for s in &req.sources {
        if let Some(p) = s.parent()
            && affected_seen.insert(p.clone())
        {
            affected.push(p);
        }
    }
    if let Some(ref d) = req.destination
        && affected_seen.insert(d.clone())
    {
        affected.push(d.clone());
    }

    if control.is_cancelled() {
        let outcomes = req
            .sources
            .iter()
            .map(|s| ItemOutcome {
                source: s.to_string_lossy(),
                destination: None,
                status: ItemStatus::Cancelled,
            })
            .collect();
        control.update_state(|s| s.phase = TransferPhase::Done);
        return WriteResult {
            operation_id: req.operation_id,
            verb: req.verb,
            outcomes,
            aborted: true,
            affected_locations: affected,
            error_message: Some("Cancelled".to_string()),
            completed_pairs: Vec::new(),
            archive_password_needed: None,
            recycle_vetoed: Vec::new(),
            merged_into_existing: false,
            child_problems: ChildProblems::default(),
            identities: Vec::new(),
            refusal: None,
        };
    }

    let Some(ref dest_dir) = req.destination else {
        control.update_state(|s| s.phase = TransferPhase::Done);
        return WriteResult {
            operation_id: req.operation_id,
            verb: req.verb,
            outcomes: req
                .sources
                .iter()
                .map(|s| ItemOutcome {
                    source: s.to_string_lossy(),
                    destination: None,
                    status: ItemStatus::Failed(-1),
                })
                .collect(),
            aborted: false,
            affected_locations: affected,
            error_message: Some("Missing destination folder.".to_string()),
            completed_pairs: Vec::new(),
            archive_password_needed: None,
            recycle_vetoed: Vec::new(),
            merged_into_existing: false,
            child_problems: ChildProblems::default(),
            identities: Vec::new(),
            refusal: None,
        };
    };

    let dest_ext = dest_dir.to_extended_wide_z();
    let dest_attrs = unsafe { GetFileAttributesW(PCWSTR(dest_ext.as_ptr())) };
    if dest_attrs == INVALID_FILE_ATTRIBUTES || (dest_attrs & FILE_ATTRIBUTE_DIRECTORY.0) == 0 {
        control.update_state(|s| s.phase = TransferPhase::Done);
        return WriteResult {
            operation_id: req.operation_id,
            verb: req.verb,
            outcomes: req
                .sources
                .iter()
                .map(|s| ItemOutcome {
                    source: s.to_string_lossy(),
                    destination: None,
                    status: ItemStatus::Failed(3),
                })
                .collect(),
            aborted: false,
            affected_locations: affected,
            error_message: Some("Destination folder does not exist.".to_string()),
            completed_pairs: Vec::new(),
            archive_password_needed: None,
            recycle_vetoed: Vec::new(),
            merged_into_existing: false,
            child_problems: ChildProblems::default(),
            identities: Vec::new(),
            refusal: None,
        };
    }

    let owner = HWND(req.owner_hwnd as *mut _);
    let mut ctx = TransferCtx::new(control, owner, req.rename_on_collision);
    if !req.targets.is_empty() {
        // An exact move never asks, replaces, merges or picks another name.
        ctx.remembered_file_conflict = Some(ConflictResolution::Skip);
        ctx.remembered_folder_conflict = Some(ConflictResolution::Skip);
    }
    let mut outcomes: Vec<ItemOutcome> = Vec::with_capacity(req.sources.len());
    let mut completed_pairs: Vec<(WidePath, WidePath)> = Vec::new();
    let mut merged_into_existing = false;
    // (source, attributes, replace already approved, copy under a new name, index in the request)
    let mut cross_or_copy_sources: Vec<(WidePath, u32, bool, bool, usize)> = Vec::new();
    // The UI compares path text only; junctions, subst drives and shares need real identities.
    let mut dest_chain = DestinationChain::open(dest_dir);
    let mut last_parent: Option<(WidePath, bool)> = None;
    let mut first_error: Option<String> = None;

    for (index, src) in req.sources.iter().enumerate() {
        ctx.source_index = index;
        if ctx.wait_pause_or_cancel() {
            outcomes.push(ItemOutcome {
                source: src.to_string_lossy(),
                destination: None,
                status: ItemStatus::Cancelled,
            });
            continue;
        }
        let src_ext = src.to_extended_wide_z();
        let src_attrs = unsafe { GetFileAttributesW(PCWSTR(src_ext.as_ptr())) };
        if src_attrs == INVALID_FILE_ATTRIBUTES {
            let err_code = unsafe { GetLastError() }.0 as i32;
            if first_error.is_none() {
                first_error = Some(format!("Source item not found: {}", src.display_name()));
            }
            outcomes.push(ItemOutcome {
                source: src.to_string_lossy(),
                destination: None,
                status: ItemStatus::Failed(err_code.max(2)),
            });
            continue;
        }

        let is_real_dir = (src_attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0
            && !is_name_surrogate_path(src, src_attrs);
        if is_real_dir && dest_chain.is_inside(src) {
            first_error.get_or_insert_with(|| into_itself_message(src));
            outcomes.push(ItemOutcome {
                source: src.to_string_lossy(),
                destination: None,
                status: INTO_ITSELF,
            });
            continue;
        }
        let already_in_dest = match (src.parent(), &last_parent) {
            (Some(p), Some((known, same))) if p == *known => *same,
            (Some(p), _) => {
                let same = dest_chain.is_dir(&p);
                last_parent = Some((p, same));
                same
            }
            (None, _) => false,
        };
        if already_in_dest && req.verb == WriteVerb::Move && !req.rename_on_collision {
            first_error
                .get_or_insert_with(|| "Source and destination folders are the same.".to_string());
            outcomes.push(ItemOutcome {
                source: src.to_string_lossy(),
                destination: None,
                status: ItemStatus::Failed(ERROR_ALREADY_EXISTS.0 as i32),
            });
            continue;
        }

        if req.verb == WriteVerb::Move && !req.rename_on_collision {
            let leaf_u16 = src.file_name_u16();
            let dst_path = match req.targets.get(index) {
                Some(target) => target.clone(),
                None => dest_dir.join_child(leaf_u16),
            };
            let dst_ext = dst_path.to_extended_wide_z();
            let is_dir = (src_attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
            let is_surrogate = is_name_surrogate_path(src, src_attrs);

            let move_res = loop {
                // `execute_exact_moves` leaves only moves to another volume to this function.
                #[cfg(test)]
                if control.no_native_move.load(Ordering::Acquire)
                    || !req.targets.is_empty() && control.other_volume.load(Ordering::Acquire)
                {
                    break Err(Ok(ERROR_NOT_SAME_DEVICE.to_hresult().into()));
                }
                if let Some(refused) = refuse_unexpected_source(req, index) {
                    break Err(Err(refused));
                }
                match unsafe {
                    MoveFileExW(
                        PCWSTR(src_ext.as_ptr()),
                        PCWSTR(dst_ext.as_ptr()),
                        MOVE_FILE_FLAGS(0),
                    )
                } {
                    Ok(()) => break Ok(()),
                    Err(e) => {
                        let code = e.code().0;
                        if let Some(choice) = ctx.ask_retry_if_locked(src, code) {
                            match choice {
                                LockedFileResolution::Retry => continue,
                                LockedFileResolution::Skip | LockedFileResolution::SkipAll => {
                                    break Err(Err(ItemStatus::Skipped));
                                }
                                LockedFileResolution::Cancel => {
                                    break Err(Err(ItemStatus::Cancelled));
                                }
                            }
                        }
                        break Err(Ok(e));
                    }
                }
            };

            match move_res {
                Ok(()) => {
                    if completed_pairs.len() < MAX_UNDO_PAIRS {
                        completed_pairs.push((src.clone(), dst_path.clone()));
                    }
                    outcomes.push(ItemOutcome {
                        source: src.to_string_lossy(),
                        destination: Some(dst_path.to_string_lossy()),
                        status: ItemStatus::Completed,
                    });
                    continue;
                }
                Err(Err(status)) => {
                    outcomes.push(ItemOutcome {
                        source: src.to_string_lossy(),
                        destination: None,
                        status,
                    });
                    continue;
                }
                Err(Ok(e)) => {
                    let win_err = WIN32_ERROR((e.code().0 as u32) & 0xFFFF);
                    if win_err == ERROR_ALREADY_EXISTS || win_err == ERROR_FILE_EXISTS {
                        let tgt_attrs = unsafe { GetFileAttributesW(PCWSTR(dst_ext.as_ptr())) };
                        let tgt_is_dir = tgt_attrs != INVALID_FILE_ATTRIBUTES
                            && (tgt_attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                        let expected_dst_id = if !is_dir && !tgt_is_dir {
                            capture_file_identity(&dst_path)
                        } else {
                            None
                        };

                        let choice = ctx.resolve_conflict(src, &dst_path, is_dir && tgt_is_dir);
                        // The question can stay open for a long time.
                        if matches!(
                            choice,
                            ConflictResolution::Replace | ConflictResolution::KeepBoth
                        ) && let Some(status) = refuse_unexpected_source(req, index)
                        {
                            outcomes.push(ItemOutcome {
                                source: src.to_string_lossy(),
                                destination: None,
                                status,
                            });
                            continue;
                        }
                        match choice {
                            ConflictResolution::Replace => {
                                let cur_tgt_attrs =
                                    unsafe { GetFileAttributesW(PCWSTR(dst_ext.as_ptr())) };
                                let cur_tgt_exists = cur_tgt_attrs != INVALID_FILE_ATTRIBUTES;
                                let cur_tgt_is_dir = cur_tgt_exists
                                    && (cur_tgt_attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                                let cur_tgt_is_surrogate = cur_tgt_exists
                                    && is_name_surrogate_path(&dst_path, cur_tgt_attrs);

                                if cur_tgt_exists && is_dir != cur_tgt_is_dir {
                                    if first_error.is_none() {
                                        first_error = Some(format!(
                                            "Cannot replace {} '{}' with a {}.",
                                            if cur_tgt_is_dir { "directory" } else { "file" },
                                            dst_path.display_name(),
                                            if is_dir { "directory" } else { "file" }
                                        ));
                                    }
                                    outcomes.push(ItemOutcome {
                                        source: src.to_string_lossy(),
                                        destination: None,
                                        status: REFUSED,
                                    });
                                    continue;
                                }

                                if !is_dir && !cur_tgt_is_dir {
                                    if is_surrogate || cur_tgt_is_surrogate {
                                        if first_error.is_none() {
                                            first_error = Some(format!(
                                                "Cannot replace reparse point '{}'.",
                                                dst_path.display_name()
                                            ));
                                        }
                                        outcomes.push(ItemOutcome {
                                            source: src.to_string_lossy(),
                                            destination: None,
                                            status: REFUSED,
                                        });
                                        continue;
                                    }
                                    // A rename cannot lose data when identity is unreadable, so
                                    // only a proven match is refused.
                                    if let Some((status, why)) =
                                        TransferCtx::refuse_self_replace(src, &dst_path, false)
                                    {
                                        first_error.get_or_insert(why);
                                        outcomes.push(ItemOutcome {
                                            source: src.to_string_lossy(),
                                            destination: None,
                                            status,
                                        });
                                        continue;
                                    }
                                    loop {
                                        match commit_replace_file(
                                            &src_ext,
                                            &dst_path,
                                            &dst_ext,
                                            expected_dst_id,
                                            MOVE_FILE_FLAGS(0),
                                        ) {
                                            Ok(()) => {
                                                if completed_pairs.len() < MAX_UNDO_PAIRS {
                                                    completed_pairs
                                                        .push((src.clone(), dst_path.clone()));
                                                }
                                                outcomes.push(ItemOutcome {
                                                    source: src.to_string_lossy(),
                                                    destination: Some(dst_path.to_string_lossy()),
                                                    status: ItemStatus::Completed,
                                                });
                                                break;
                                            }
                                            Err((st, detail)) => {
                                                if let ItemStatus::Failed(code) = st
                                                    && let Some(choice) =
                                                        ctx.ask_retry_if_locked(&dst_path, code)
                                                {
                                                    match choice {
                                                        LockedFileResolution::Retry => {
                                                            let Some(status) =
                                                                refuse_unexpected_source(
                                                                    req, index,
                                                                )
                                                            else {
                                                                continue;
                                                            };
                                                            outcomes.push(ItemOutcome {
                                                                source: src.to_string_lossy(),
                                                                destination: None,
                                                                status,
                                                            });
                                                            break;
                                                        }
                                                        LockedFileResolution::Skip
                                                        | LockedFileResolution::SkipAll => {
                                                            outcomes.push(ItemOutcome {
                                                                source: src.to_string_lossy(),
                                                                destination: None,
                                                                status: ItemStatus::Skipped,
                                                            });
                                                            break;
                                                        }
                                                        LockedFileResolution::Cancel => {
                                                            outcomes.push(ItemOutcome {
                                                                source: src.to_string_lossy(),
                                                                destination: None,
                                                                status: ItemStatus::Cancelled,
                                                            });
                                                            break;
                                                        }
                                                    }
                                                }
                                                if first_error.is_none() {
                                                    first_error = detail.or_else(|| {
                                                        Some(format!(
                                                            "Failed to replace '{}'.",
                                                            dst_path.display_name()
                                                        ))
                                                    });
                                                }
                                                outcomes.push(ItemOutcome {
                                                    source: src.to_string_lossy(),
                                                    destination: None,
                                                    status: st,
                                                });
                                                break;
                                            }
                                        }
                                    }
                                    continue;
                                }

                                if is_surrogate || cur_tgt_is_surrogate {
                                    if first_error.is_none() {
                                        first_error = Some(format!(
                                            "Cannot merge reparse point '{}'.",
                                            src.display_name()
                                        ));
                                    }
                                    outcomes.push(ItemOutcome {
                                        source: src.to_string_lossy(),
                                        destination: None,
                                        status: REFUSED,
                                    });
                                    continue;
                                }

                                // Directory merge/replace falls through to recursive merge-move.
                                cross_or_copy_sources.push((
                                    src.clone(),
                                    src_attrs,
                                    true,
                                    false,
                                    index,
                                ));
                                continue;
                            }
                            ConflictResolution::KeepBoth => {
                                let name = src.display_name();
                                match move_unique_keep_both(
                                    &src_ext,
                                    dest_dir,
                                    &name,
                                    is_dir,
                                    None,
                                    MOVE_FILE_FLAGS(0),
                                ) {
                                    Ok(committed) => {
                                        if completed_pairs.len() < MAX_UNDO_PAIRS {
                                            completed_pairs.push((src.clone(), committed.clone()));
                                        }
                                        outcomes.push(ItemOutcome {
                                            source: src.to_string_lossy(),
                                            destination: Some(committed.to_string_lossy()),
                                            status: ItemStatus::Completed,
                                        });
                                    }
                                    Err(code) => {
                                        if first_error.is_none() {
                                            first_error = Some(format!(
                                                "Failed to move '{}': {}",
                                                src.display_name(),
                                                format_win32_error(code as u32)
                                            ));
                                        }
                                        outcomes.push(ItemOutcome {
                                            source: src.to_string_lossy(),
                                            destination: None,
                                            status: ItemStatus::Failed(code),
                                        });
                                    }
                                }
                                continue;
                            }
                            ConflictResolution::Skip => {
                                outcomes.push(ItemOutcome {
                                    source: src.to_string_lossy(),
                                    destination: None,
                                    status: ItemStatus::Skipped,
                                });
                                continue;
                            }
                            ConflictResolution::Cancel => {
                                outcomes.push(ItemOutcome {
                                    source: src.to_string_lossy(),
                                    destination: None,
                                    status: ItemStatus::Cancelled,
                                });
                                continue;
                            }
                        }
                    } else if win_err.0 == ERROR_NOT_SAME_DEVICE_CODE {
                        cross_or_copy_sources.push((src.clone(), src_attrs, false, false, index));
                        continue;
                    }
                    if first_error.is_none() {
                        first_error = Some(format_win32_error(e.code().0 as u32));
                    }
                    outcomes.push(ItemOutcome {
                        source: src.to_string_lossy(),
                        destination: None,
                        status: ItemStatus::Failed(e.code().0),
                    });
                }
            }
        } else {
            // Copying within one folder always means "keep both", whatever name it was reached by.
            let auto_rename = req.rename_on_collision || already_in_dest;
            cross_or_copy_sources.push((src.clone(), src_attrs, false, auto_rename, index));
        }
    }

    if !cross_or_copy_sources.is_empty() && !control.is_cancelled() {
        let dest_identified = dest_chain.is_identified();
        let is_move = req.verb == WriteVerb::Move;
        let other_volume: Vec<bool> = cross_or_copy_sources
            .iter()
            .map(|(src, ..)| {
                is_move
                    && !dest_chain
                        .dir
                        .as_ref()
                        .zip(ResolvedEntry::open(src).as_ref())
                        .is_some_and(|(d, s)| d.is_same_volume(s))
            })
            .collect();
        #[cfg(test)]
        let other_volume: Vec<bool> = other_volume
            .iter()
            .map(|&other| other || (is_move && control.other_volume.load(Ordering::Acquire)))
            .collect();
        if dest_chain.is_incomplete() {
            ctx.dest_to_find = dest_chain.dir.take();
        }
        let mut contains_dest = vec![false; cross_or_copy_sources.len()];
        let mut depth_limits = vec![None; cross_or_copy_sources.len()];
        let mut need_space = Vec::new();
        let mut space_bytes = 0u64;
        for (i, (src, attrs, top_level_replace, auto_rename, _)) in
            cross_or_copy_sources.iter().enumerate()
        {
            let bytes_before = ctx.bytes_total;
            ctx.max_depth = 0;
            ctx.can_rename = is_move && *top_level_replace;
            let scanned = ctx.scan_entry(src, *attrs);
            if scanned.is_ok() && !dest_identified {
                depth_limits[i] = Some(ctx.max_depth);
            }
            if let Err(err) = scanned {
                if control.is_cancelled() {
                    break;
                }
                let ScanError::Os(code) = err else {
                    contains_dest[i] = true;
                    continue;
                };
                if first_error.is_none() {
                    first_error = Some(format!(
                        "Failed scanning '{}': {}",
                        src.display_name(),
                        format_win32_error(code as u32)
                    ));
                }
            }
            // Within one volume a move only renames.
            if !is_move || other_volume[i] {
                let may_replace = !auto_rename && req.targets.is_empty();
                let target = may_replace.then(|| dest_dir.join_child(src.file_name_u16()));
                need_space.push((src, target));
                space_bytes = space_bytes.saturating_add(ctx.bytes_total - bytes_before);
            }
        }
        if !control.is_cancelled() {
            ctx.check_space(dest_dir, space_bytes, &need_space);
        }
        ctx.publish_progress(TransferPhase::Transferring, "", 0, 0, true);

        for (i, (src, _, top_level_replace, auto_rename, index)) in
            cross_or_copy_sources.iter().enumerate()
        {
            if control.is_cancelled() {
                outcomes.push(ItemOutcome {
                    source: src.to_string_lossy(),
                    destination: None,
                    status: ItemStatus::Cancelled,
                });
                continue;
            }
            if contains_dest[i] {
                first_error.get_or_insert_with(|| into_itself_message(src));
                outcomes.push(ItemOutcome {
                    source: src.to_string_lossy(),
                    destination: None,
                    status: INTO_ITSELF,
                });
                continue;
            }
            if let Some(status) = refuse_unexpected_source(req, *index) {
                outcomes.push(ItemOutcome {
                    source: src.to_string_lossy(),
                    destination: None,
                    status,
                });
                continue;
            }
            ctx.source_index = *index;
            ctx.exact_target = req.targets.get(*index).cloned();
            ctx.expected_source = expected_source(req, *index).map(|id| (src.clone(), id));
            ctx.rename_on_collision = *auto_rename;
            ctx.depth_limit = depth_limits[i];
            ctx.merged_into_existing = false;
            ctx.in_both_places = false;
            // Only a folder on the destination volume gets here with its merge already approved.
            ctx.can_rename = is_move && *top_level_replace;
            ctx.flush_copies = other_volume[i];
            let (st, dst_opt, detail) =
                ctx.copy_entry_recursive(src, dest_dir, true, is_move, *top_level_replace);
            if ctx.merged_into_existing {
                // Undo moves a recorded destination back whole, so a folder that also holds other
                // files must not be recorded, not even for an earlier source of this batch that
                // created it.
                merged_into_existing = true;
                let merged = dest_dir.join_child(src.file_name_u16());
                // The source may be named like the existing folder's 8.3 short name.
                let real = ResolvedEntry::open(&merged)
                    .and_then(|e| e.final_path)
                    .map_or_else(
                        || merged.clone(),
                        |p| dest_dir.join_child(p.file_name_u16()),
                    );
                completed_pairs.retain(|(_, dst)| {
                    ![&merged, &real]
                        .iter()
                        .any(|m| eq_ordinal_ignore_case(dst.as_slice(), m.as_slice()))
                });
            }
            if let Some(d) = detail {
                if first_error.is_none() {
                    first_error = Some(d);
                }
            } else if matches!(st, ItemStatus::Failed(c) if first_error.is_none() && c != 0)
                && let ItemStatus::Failed(code) = st
            {
                first_error = Some(format!(
                    "Failed to {} '{}': {}",
                    if is_move { "move" } else { "copy" },
                    src.display_name(),
                    format_win32_error(code as u32)
                ));
            }
            if st == ItemStatus::Completed
                && !ctx.merged_into_existing
                && let Some(ref d) = dst_opt
                && completed_pairs.len() < MAX_UNDO_PAIRS
            {
                completed_pairs.push((src.clone(), d.clone()));
            }
            // `st` can be the problem of a child, which says nothing about the whole item.
            let st = match st {
                ItemStatus::Completed => st,
                _ if !req.targets.is_empty() && ctx.in_both_places => ITEM_IN_BOTH_PLACES,
                _ => st,
            };
            outcomes.push(ItemOutcome {
                source: src.to_string_lossy(),
                destination: if st == ItemStatus::Completed {
                    dst_opt.map(|p| p.to_string_lossy())
                } else {
                    None
                },
                status: st,
            });
        }
    } else if !cross_or_copy_sources.is_empty() && control.is_cancelled() {
        for (src, ..) in &cross_or_copy_sources {
            outcomes.push(ItemOutcome {
                source: src.to_string_lossy(),
                destination: None,
                status: ItemStatus::Cancelled,
            });
        }
    }

    if outcomes.len() < req.sources.len() {
        for s in req.sources.iter().skip(outcomes.len()) {
            outcomes.push(ItemOutcome {
                source: s.to_string_lossy(),
                destination: None,
                status: if control.is_cancelled() {
                    ItemStatus::Cancelled
                } else {
                    ItemStatus::Skipped
                },
            });
        }
    }

    let aborted = control.is_cancelled();
    if aborted && first_error.is_none() {
        first_error = Some("Operation cancelled.".to_string());
    }
    ctx.publish_progress(TransferPhase::Done, "", 0, 0, true);
    ctx.child_problems.not_for_retry = ctx.excluded_sources(&req.sources);

    WriteResult {
        operation_id: req.operation_id,
        verb: req.verb,
        outcomes,
        aborted,
        affected_locations: affected,
        error_message: first_error,
        completed_pairs,
        archive_password_needed: None,
        recycle_vetoed: Vec::new(),
        merged_into_existing,
        child_problems: ctx.child_problems,
        identities: Vec::new(),
        refusal: None,
    }
}

/// Why source `index` must not be touched: it is gone, or no longer the item the request was made
/// for. Undo and Redo (with `targets`) also refuse items whose identity was never known.
fn refuse_unexpected_source(req: &WriteRequest, index: usize) -> Option<ItemStatus> {
    check_item_identity(&req.sources[index], expected_source(req, index)?).err()
}

/// The identity that source `index` must have. `None` when it need not be checked.
fn expected_source(req: &WriteRequest, index: usize) -> Option<Option<FileIdentity>> {
    let expected = req.expected_ids.as_ref()?.get(index).copied().flatten();
    let is_strict = !req.targets.is_empty();
    (is_strict || expected.as_ref().is_some_and(is_usable)).then_some(expected)
}

/// Check that `path` is still the item with the identity `expected`. An item whose identity was
/// never known cannot be told apart from a replacement, so it is refused as well.
pub fn check_item_identity(
    path: &WidePath,
    expected: Option<FileIdentity>,
) -> std::result::Result<(), ItemStatus> {
    match query_file_identity(path) {
        Ok(id) if is_usable(&id) && Some(id) == expected => Ok(()),
        Ok(_) => Err(ITEM_REPLACED),
        Err(e) if [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND].contains(&win32_error(&e)) => {
            Err(ITEM_MISSING)
        }
        Err(e) => Err(ItemStatus::Failed(win32_error(&e).0 as i32)),
    }
}

/// Move each source to exactly `req.targets` at the same position, for Undo and Redo. An item is
/// only moved while it is the one in `req.expected_ids`, and never onto something that exists.
/// `outcomes` has one entry per source, in the order of the request.
pub fn execute_exact_moves(req: &WriteRequest, control: &Arc<TransferControl>) -> WriteResult {
    let mut ctx = TransferCtx::new_without_buffer(control, HWND(req.owner_hwnd as *mut _));
    ctx.files_total = req.sources.len() as u64;
    let mut affected: Vec<WidePath> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for dir in req
        .sources
        .iter()
        .chain(&req.targets)
        .filter_map(|p| p.parent())
    {
        if seen.insert(dir.clone()) {
            affected.push(dir);
        }
    }
    let mut statuses = vec![ItemStatus::Skipped; req.sources.len()];
    // Items for another volume, by destination folder.
    let mut other_volume: Vec<(WidePath, Vec<usize>)> = Vec::new();
    for (i, (src, target)) in req.sources.iter().zip(&req.targets).enumerate() {
        ctx.publish_progress(
            TransferPhase::Transferring,
            &src.display_name(),
            0,
            0,
            false,
        );
        statuses[i] = loop {
            if ctx.wait_pause_or_cancel() {
                break ItemStatus::Cancelled;
            }
            if let Some(refused) = refuse_unexpected_source(req, i) {
                break refused;
            }
            let (from, to) = (src.to_extended_wide_z(), target.to_extended_wide_z());
            #[cfg(test)]
            let same_volume = !control.other_volume.load(Ordering::Acquire);
            #[cfg(not(test))]
            let same_volume = true;
            let moved = if same_volume {
                unsafe {
                    MoveFileExW(
                        PCWSTR(from.as_ptr()),
                        PCWSTR(to.as_ptr()),
                        MOVE_FILE_FLAGS(0),
                    )
                }
            } else {
                Err(ERROR_NOT_SAME_DEVICE.to_hresult().into())
            };
            let Err(e) = moved else {
                break ItemStatus::Completed;
            };
            let code = win32_error(&e);
            if code == ERROR_NOT_SAME_DEVICE
                && let Some(dir) = target.parent()
            {
                if path_exists_any(target) {
                    break ItemStatus::Failed(ERROR_ALREADY_EXISTS.0 as i32);
                }
                match other_volume.iter_mut().find(|(d, _)| *d == dir) {
                    Some((_, items)) => items.push(i),
                    None => other_volume.push((dir, vec![i])),
                }
                break ItemStatus::Skipped;
            }
            match ctx.ask_retry_if_locked(src, code.0 as i32) {
                Some(LockedFileResolution::Retry) => continue,
                Some(LockedFileResolution::Cancel) => break ItemStatus::Cancelled,
                Some(_) => break ItemStatus::Skipped,
                // The source was there a moment ago.
                None if code == ERROR_FILE_NOT_FOUND => {
                    break ItemStatus::Failed(ERROR_PATH_NOT_FOUND.0 as i32);
                }
                None => break ItemStatus::Failed(code.0 as i32),
            }
        };
        ctx.files_done += 1;
    }
    let mut error_message = None;
    let mut child_problems = ChildProblems::default();
    let pick = |all: &[WidePath], items: &[usize]| items.iter().map(|&i| all[i].clone()).collect();
    for (dir, items) in other_volume {
        let part = WriteRequest {
            sources: pick(&req.sources, &items),
            targets: pick(&req.targets, &items),
            expected_ids: req.expected_ids.as_ref().map(|ids| {
                items
                    .iter()
                    .map(|&i| ids.get(i).copied().flatten())
                    .collect()
            }),
            destination: Some(dir),
            ..req.clone()
        };
        let res = execute_native_transfer(&part, control);
        // Its outcomes are in another order.
        let done: HashMap<String, ItemStatus> = res
            .outcomes
            .into_iter()
            .map(|o| (o.source, o.status))
            .collect();
        for i in items {
            if let Some(status) = done.get(&req.sources[i].to_string_lossy()) {
                statuses[i] = *status;
            }
        }
        error_message = error_message.or(res.error_message);
        child_problems.failed += res.child_problems.failed;
        child_problems.skipped += res.child_problems.skipped;
        child_problems.items.extend(res.child_problems.items);
        child_problems.items.truncate(ChildProblems::MAX_ITEMS);
        child_problems
            .not_for_retry
            .extend(res.child_problems.not_for_retry);
    }
    control.update_state(|s| s.phase = TransferPhase::Done);
    let moved = |i: &usize| statuses[*i] == ItemStatus::Completed;
    let completed: Vec<usize> = (0..statuses.len()).filter(moved).collect();
    WriteResult {
        operation_id: req.operation_id,
        verb: req.verb,
        outcomes: std::iter::zip(&req.sources, &req.targets)
            .zip(&statuses)
            .map(|((src, target), status)| ItemOutcome {
                source: src.to_string_lossy(),
                destination: (*status == ItemStatus::Completed).then(|| target.to_string_lossy()),
                status: *status,
            })
            .collect(),
        aborted: control.is_cancelled(),
        affected_locations: affected,
        error_message,
        // A copy on another volume has a new identity.
        identities: completed
            .iter()
            .map(|&i| usable_identity_no_follow(&req.targets[i]))
            .collect(),
        completed_pairs: completed
            .iter()
            .map(|&i| (req.sources[i].clone(), req.targets[i].clone()))
            .collect(),
        archive_password_needed: None,
        recycle_vetoed: Vec::new(),
        merged_into_existing: false,
        child_problems,
        refusal: None,
    }
}

fn count_delete_items(ctx: &mut TransferCtx<'_>, path: &WidePath) -> std::result::Result<(), i32> {
    if ctx.wait_pause_or_cancel() {
        return Err(0x800704C7u32 as i32);
    }
    let ext = path.to_extended_wide_z();
    let attrs = unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        ctx.files_total += 1;
        return Ok(());
    }
    let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
    let is_surrogate = is_name_surrogate_path(path, attrs);
    ctx.files_total += 1;
    if is_dir && !is_surrogate {
        let star = [b'*' as u16];
        let pat = path.join_child(&star).to_extended_wide_z();
        let mut find = WIN32_FIND_DATAW::default();
        let h = unsafe {
            FindFirstFileExW(
                PCWSTR(pat.as_ptr()),
                FindExInfoBasic,
                &mut find as *mut _ as *mut _,
                FindExSearchNameMatch,
                None,
                FIND_FIRST_EX_LARGE_FETCH,
            )
        };
        let handle = match h {
            Ok(h) if !h.is_invalid() => h,
            Ok(_) => return Ok(()),
            Err(e) => return Err(e.code().0),
        };
        let _fg = FindGuard(handle);
        loop {
            if ctx.wait_pause_or_cancel() {
                return Err(0x800704C7u32 as i32);
            }
            let name = find_entry_name(&find);
            if !is_dot_or_dotdot(&name) {
                let child = path.join_child(&name);
                let child_is_surrogate = (find.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0)
                    != 0
                    && is_name_surrogate_reparse(find.dwReserved0);
                if (find.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0 && !child_is_surrogate
                {
                    count_delete_items(ctx, &child)?;
                } else {
                    ctx.files_total += 1;
                }
            }
            if ctx.last_publish.elapsed() >= PROGRESS_PUBLISH_INTERVAL {
                let disp = path.display_name();
                ctx.publish_progress(TransferPhase::Scanning, &disp, 0, 0, false);
            }
            if unsafe { FindNextFileW(handle, &mut find) }.is_err() {
                let err = unsafe { GetLastError() };
                if err != ERROR_NO_MORE_FILES {
                    return Err(err.0 as i32);
                }
                break;
            }
        }
    }
    Ok(())
}

fn delete_entry_no_follow(
    ctx: &mut TransferCtx<'_>,
    path: &WidePath,
) -> (ItemStatus, Option<String>) {
    delete_entry_no_follow_inner(ctx, path, None, true)
}

fn delete_entry_no_follow_inner(
    ctx: &mut TransferCtx<'_>,
    path: &WidePath,
    known_meta: Option<(u32, u32)>,
    count_progress: bool,
) -> (ItemStatus, Option<String>) {
    if ctx.wait_pause_or_cancel() {
        return (ItemStatus::Cancelled, None);
    }
    let ext = path.to_extended_wide_z();
    let (attrs, is_dir, is_surrogate) = if let Some((attrs, reparse_tag)) = known_meta {
        let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
        let is_surrogate =
            (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 && is_name_surrogate_reparse(reparse_tag);
        (attrs, is_dir, is_surrogate)
    } else {
        let attrs = unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) };
        if attrs == INVALID_FILE_ATTRIBUTES {
            let code = unsafe { GetLastError() }.0.max(2) as i32;
            return (
                ItemStatus::Failed(code),
                Some(format!("Item not found: {}", path.display_name())),
            );
        }
        let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
        let is_surrogate = is_name_surrogate_path(path, attrs);
        (attrs, is_dir, is_surrogate)
    };

    // Re-verify live directory attributes right before descending so a TOCTOU swap to a
    // junction or symlink (especially across pause/yield) can never be traversed.
    let (attrs, is_dir, is_surrogate) = if is_dir && !is_surrogate && known_meta.is_some() {
        let fresh_attrs = unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) };
        if fresh_attrs == INVALID_FILE_ATTRIBUTES {
            let code = unsafe { GetLastError() }.0.max(2) as i32;
            return (
                ItemStatus::Failed(code),
                Some(format!("Item not found: {}", path.display_name())),
            );
        }
        let fresh_is_dir = (fresh_attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
        let fresh_is_surrogate = is_name_surrogate_path(path, fresh_attrs);
        (fresh_attrs, fresh_is_dir, fresh_is_surrogate)
    } else {
        (attrs, is_dir, is_surrogate)
    };

    if is_dir && !is_surrogate {
        let star = [b'*' as u16];
        let pat = path.join_child(&star).to_extended_wide_z();
        let mut find = WIN32_FIND_DATAW::default();
        let handle = match unsafe {
            FindFirstFileExW(
                PCWSTR(pat.as_ptr()),
                FindExInfoBasic,
                &mut find as *mut _ as *mut _,
                FindExSearchNameMatch,
                None,
                FIND_FIRST_EX_LARGE_FETCH,
            )
        } {
            Ok(h) if !h.is_invalid() => h,
            Ok(_) => {
                // Empty / no handle -> fall through to RemoveDirectoryW
                return remove_leaf_no_follow_inner(ctx, path, &ext, attrs, is_dir, count_progress);
            }
            Err(e) => {
                return (
                    ItemStatus::Failed(e.code().0),
                    Some(format!(
                        "Could not inspect '{}': {}",
                        path.display_name(),
                        format_win32_error(e.code().0 as u32)
                    )),
                );
            }
        };

        let mut first_failure: Option<(ItemStatus, Option<String>)> = None;
        {
            let _fg = FindGuard(handle);
            loop {
                if ctx.wait_pause_or_cancel() {
                    return (ItemStatus::Cancelled, None);
                }
                let child_u16 = find_entry_name(&find);
                if !is_dot_or_dotdot(&child_u16) {
                    let child = path.join_child(&child_u16);
                    let child_meta = Some((find.dwFileAttributes, find.dwReserved0));
                    let (st, detail) =
                        delete_entry_no_follow_inner(ctx, &child, child_meta, count_progress);
                    if st == ItemStatus::Cancelled {
                        return (ItemStatus::Cancelled, None);
                    }
                    ctx.note_child_status(st);
                    if st != ItemStatus::Completed && first_failure.is_none() {
                        first_failure = Some((st, detail));
                    }
                }
                if unsafe { FindNextFileW(handle, &mut find) }.is_err() {
                    let err = unsafe { GetLastError() };
                    if err != ERROR_NO_MORE_FILES {
                        let failed = ItemStatus::Failed(err.0 as i32);
                        ctx.note_child_status(failed);
                        first_failure.get_or_insert_with(|| {
                            let why = format!(
                                "Could not finish enumerating '{}': {}",
                                path.display_name(),
                                format_win32_error(err.0)
                            );
                            (failed, Some(why))
                        });
                    }
                    break;
                }
            }
        }
        if let Some(fail) = first_failure {
            if count_progress {
                ctx.files_done += 1;
            }
            ctx.publish_progress(
                TransferPhase::Transferring,
                &path.display_name(),
                0,
                0,
                false,
            );
            return fail;
        }
    }

    remove_leaf_no_follow_inner(ctx, path, &ext, attrs, is_dir, count_progress)
}

fn remove_leaf_no_follow_inner(
    ctx: &mut TransferCtx<'_>,
    path: &WidePath,
    ext: &[u16],
    attrs: u32,
    is_dir: bool,
    count_progress: bool,
) -> (ItemStatus, Option<String>) {
    loop {
        if ctx.wait_pause_or_cancel() {
            return (ItemStatus::Cancelled, None);
        }
        if (attrs & FILE_ATTRIBUTE_READONLY.0) != 0 {
            let cleared = attrs & !FILE_ATTRIBUTE_READONLY.0;
            let _ = unsafe {
                SetFileAttributesW(PCWSTR(ext.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(cleared))
            };
        }
        let res = unsafe {
            if is_dir {
                RemoveDirectoryW(PCWSTR(ext.as_ptr()))
            } else {
                DeleteFileW(PCWSTR(ext.as_ptr()))
            }
        };
        match res {
            Ok(()) => {
                if count_progress {
                    ctx.files_done += 1;
                }
                ctx.publish_progress(
                    TransferPhase::Transferring,
                    &path.display_name(),
                    0,
                    0,
                    false,
                );
                return (ItemStatus::Completed, None);
            }
            Err(e) => {
                let code = e.code().0;
                if let Some(choice) = ctx.ask_retry_if_locked(path, code) {
                    match choice {
                        LockedFileResolution::Retry => continue,
                        LockedFileResolution::Skip | LockedFileResolution::SkipAll => {
                            if count_progress {
                                ctx.files_done += 1;
                            }
                            ctx.publish_progress(
                                TransferPhase::Transferring,
                                &path.display_name(),
                                0,
                                0,
                                false,
                            );
                            return (ItemStatus::Skipped, None);
                        }
                        LockedFileResolution::Cancel => {
                            return (ItemStatus::Cancelled, None);
                        }
                    }
                }
                if count_progress {
                    ctx.files_done += 1;
                }
                ctx.publish_progress(
                    TransferPhase::Transferring,
                    &path.display_name(),
                    0,
                    0,
                    false,
                );
                return (
                    ItemStatus::Failed(code),
                    Some(format!(
                        "Could not delete '{}': {}",
                        path.display_name(),
                        format_win32_error(code as u32)
                    )),
                );
            }
        }
    }
}

pub fn execute_permanent_delete(req: &WriteRequest, control: &Arc<TransferControl>) -> WriteResult {
    let mut affected = Vec::new();
    let mut affected_seen = std::collections::HashSet::new();
    for s in &req.sources {
        if let Some(p) = s.parent()
            && affected_seen.insert(p.clone())
        {
            affected.push(p);
        }
    }

    if control.is_cancelled() {
        let outcomes = req
            .sources
            .iter()
            .map(|s| ItemOutcome {
                source: s.to_string_lossy(),
                destination: None,
                status: ItemStatus::Cancelled,
            })
            .collect();
        control.update_state(|s| s.phase = TransferPhase::Done);
        return WriteResult {
            operation_id: req.operation_id,
            verb: req.verb,
            outcomes,
            aborted: true,
            affected_locations: affected,
            error_message: Some("Cancelled".to_string()),
            completed_pairs: Vec::new(),
            archive_password_needed: None,
            recycle_vetoed: Vec::new(),
            merged_into_existing: false,
            child_problems: ChildProblems::default(),
            identities: Vec::new(),
            refusal: None,
        };
    }

    let owner = HWND(req.owner_hwnd as *mut _);
    let mut ctx = TransferCtx::new_without_buffer(control, owner);
    let mut first_error: Option<String> = None;

    for src in &req.sources {
        if let Err(code) = count_delete_items(&mut ctx, src) {
            if control.is_cancelled() {
                break;
            }
            if first_error.is_none() {
                first_error = Some(format!(
                    "Failed scanning '{}': {}",
                    src.display_name(),
                    format_win32_error(code as u32)
                ));
            }
        }
    }
    ctx.publish_progress(TransferPhase::Transferring, "", 0, 0, true);

    let mut outcomes = Vec::with_capacity(req.sources.len());
    for (i, src) in req.sources.iter().enumerate() {
        ctx.source_index = i;
        if ctx.wait_pause_or_cancel() {
            outcomes.push(ItemOutcome {
                source: src.to_string_lossy(),
                destination: None,
                status: ItemStatus::Cancelled,
            });
            continue;
        }
        if let Some(expected) = &req.expected_ids {
            let expected = expected.get(i).copied().flatten();
            if expected.is_none() || usable_identity_no_follow(src) != expected {
                first_error.get_or_insert_with(|| {
                    format!(
                        "'{}' was not deleted: could not verify that it is still the item you \
                         were asked about.",
                        src.display_name()
                    )
                });
                outcomes.push(ItemOutcome {
                    source: src.to_string_lossy(),
                    destination: None,
                    status: ItemStatus::Skipped,
                });
                continue;
            }
        }
        let (st, detail) = delete_entry_no_follow(&mut ctx, src);
        if st != ItemStatus::Completed
            && first_error.is_none()
            && let Some(d) = detail
        {
            first_error = Some(d);
        }
        outcomes.push(ItemOutcome {
            source: src.to_string_lossy(),
            destination: None,
            status: st,
        });
    }

    let aborted = control.is_cancelled();
    if aborted && first_error.is_none() {
        first_error = Some("Operation cancelled.".to_string());
    }
    ctx.publish_progress(TransferPhase::Done, "", 0, 0, true);

    WriteResult {
        operation_id: req.operation_id,
        verb: req.verb,
        outcomes,
        aborted,
        affected_locations: affected,
        error_message: first_error,
        completed_pairs: Vec::new(),
        archive_password_needed: None,
        recycle_vetoed: Vec::new(),
        merged_into_existing: false,
        child_problems: ChildProblems {
            not_for_retry: ctx.excluded_sources(&req.sources),
            ..Default::default()
        },
        identities: Vec::new(),
        refusal: None,
    }
}

const EMPTY_RECYCLE_CHUNK_SIZE: usize = 64;

struct RecycleDeleteUnit {
    r_path: Option<WidePath>,
    r_meta: Option<(u32, u32)>,
    i_path: Option<WidePath>,
    i_meta: Option<(u32, u32)>,
}

struct EmptyPublishState {
    last_publish: Instant,
    last_rate_at: Instant,
    last_rate_done: u64,
    smoothed_ips: f64,
}

struct EmptyRecycleShared<'a> {
    control: &'a Arc<TransferControl>,
    owner_hwnd_raw: isize,
    skip_all_locked: AtomicBool,
    locked_prompt_mu: Mutex<()>,
    files_done: AtomicU64,
    files_total: AtomicU64,
    publish_mu: Mutex<EmptyPublishState>,
}

impl<'a> EmptyRecycleShared<'a> {
    fn new(control: &'a Arc<TransferControl>, owner_hwnd_raw: isize) -> Self {
        let now = Instant::now();
        Self {
            control,
            owner_hwnd_raw,
            skip_all_locked: AtomicBool::new(false),
            locked_prompt_mu: Mutex::new(()),
            files_done: AtomicU64::new(0),
            files_total: AtomicU64::new(0),
            publish_mu: Mutex::new(EmptyPublishState {
                last_publish: now.checked_sub(PROGRESS_PUBLISH_INTERVAL).unwrap_or(now),
                last_rate_at: now,
                last_rate_done: 0,
                smoothed_ips: 0.0,
            }),
        }
    }

    fn is_publish_due(&self) -> bool {
        self.publish_mu
            .try_lock()
            .is_ok_and(|st| st.last_publish.elapsed() >= PROGRESS_PUBLISH_INTERVAL)
    }

    fn maybe_publish_progress(
        &self,
        phase: TransferPhase,
        name_fn: impl FnOnce() -> String,
        force: bool,
    ) {
        let mut st = if force {
            self.publish_mu.lock().unwrap_or_else(|e| e.into_inner())
        } else {
            let Ok(g) = self.publish_mu.try_lock() else {
                return;
            };
            g
        };
        if !force && st.last_publish.elapsed() < PROGRESS_PUBLISH_INTERVAL {
            return;
        }
        let now = Instant::now();
        st.last_publish = now;
        let files_done = self.files_done.load(Ordering::Relaxed);
        let files_total = self.files_total.load(Ordering::Relaxed);
        let is_paused = self.control.is_paused();
        let is_cancelled = self.control.is_cancelled();

        if !is_paused && phase == TransferPhase::Transferring {
            let elapsed = now.duration_since(st.last_rate_at);
            if elapsed >= Duration::from_millis(250) {
                let delta = files_done.saturating_sub(st.last_rate_done);
                let instant_ips = delta as f64 / elapsed.as_secs_f64();
                st.smoothed_ips = if st.smoothed_ips <= 0.0 {
                    instant_ips
                } else {
                    st.smoothed_ips * 0.7 + instant_ips * 0.3
                };
                st.last_rate_at = now;
                st.last_rate_done = files_done;
            }
        } else if is_paused {
            st.last_rate_at = now;
            st.last_rate_done = files_done;
        }

        let ips = st.smoothed_ips;
        let eta_secs = if phase == TransferPhase::Transferring && ips >= 1.0 {
            let rem = files_total.saturating_sub(files_done);
            Some(((rem as f64) / ips).ceil() as u64)
        } else {
            None
        };
        let eff_phase = if is_paused && phase != TransferPhase::Done {
            TransferPhase::Paused
        } else {
            phase
        };
        drop(st);

        let current_item = name_fn();
        self.control.update_state(|s| {
            s.phase = eff_phase;
            if !current_item.is_empty() {
                s.current_item = current_item;
            }
            s.files_done = files_done;
            s.files_total = files_total;
            s.speed_bps = ips;
            s.eta_secs = eta_secs;
            s.is_paused = is_paused;
            s.is_cancelled = is_cancelled;
        });
    }

    fn ask_retry_if_locked(&self, path: &WidePath, code: i32) -> Option<LockedFileResolution> {
        if !is_sharing_or_lock_error(code) || self.owner_hwnd_raw == 0 {
            return None;
        }
        if self.skip_all_locked.load(Ordering::Acquire) {
            return Some(LockedFileResolution::Skip);
        }
        let _guard = self
            .locked_prompt_mu
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.skip_all_locked.load(Ordering::Acquire) {
            return Some(LockedFileResolution::Skip);
        }
        if self.control.is_cancelled() {
            return Some(LockedFileResolution::Cancel);
        }
        let prompt = LockedFilePrompt {
            file_name: path.display_name(),
            path: path.to_string_lossy(),
            error_message: format_win32_error(code as u32),
            locking_processes: find_locking_processes(path),
            shortage: None,
        };
        let res = self
            .control
            .ask_locked_file(prompt, HWND(self.owner_hwnd_raw as *mut _));
        match res {
            LockedFileResolution::SkipAll => {
                self.skip_all_locked.store(true, Ordering::Release);
                Some(LockedFileResolution::Skip)
            }
            LockedFileResolution::Cancel => {
                self.control.request_cancel();
                Some(LockedFileResolution::Cancel)
            }
            other => Some(other),
        }
    }
}

fn lowercase_u16_key(units: &[u16]) -> Vec<u16> {
    units
        .iter()
        .map(|&u| {
            if u < 128 {
                (u as u8 as char).to_ascii_lowercase() as u16
            } else {
                u
            }
        })
        .collect()
}

fn rb_dir_display_label(rb_dir: &WidePath) -> String {
    rb_dir
        .parent()
        .map(|p| p.to_string_lossy())
        .unwrap_or_else(|| rb_dir.to_string_lossy())
}

fn unit_display_label(unit: &RecycleDeleteUnit) -> String {
    if let Some(ref ip) = unit.i_path
        && let Some(orig) = crate::fs::recycle_bin::read_recycle_original_name(ip)
    {
        return orig;
    }
    unit.r_path
        .as_ref()
        .or(unit.i_path.as_ref())
        .map(|p| p.display_name())
        .unwrap_or_default()
}

fn scan_recycle_dir_units(
    shared: &EmptyRecycleShared<'_>,
    rb_dir: &WidePath,
) -> Option<Vec<RecycleDeleteUnit>> {
    if shared.control.wait_if_paused_or_cancelled().0 {
        return None;
    }
    let star = [b'*' as u16];
    let pat = rb_dir.join_child(&star).to_extended_wide_z();
    let mut find = WIN32_FIND_DATAW::default();
    let handle = match unsafe {
        FindFirstFileExW(
            PCWSTR(pat.as_ptr()),
            FindExInfoBasic,
            &mut find as *mut _ as *mut _,
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    } {
        Ok(h) if !h.is_invalid() => h,
        _ => return Some(Vec::new()),
    };
    let _fg = FindGuard(handle);

    // Preserve FindNextFileW (NTFS B-tree) order for $R* entries so disk deletes stay sequential.
    let mut r_list: Vec<(Vec<u16>, Vec<u16>, u32, u32)> = Vec::new();
    let mut i_map: HashMap<Vec<u16>, (Vec<u16>, u32, u32)> = HashMap::new();
    let dollar = b'$' as u16;
    let i_lo = b'i' as u16;
    let i_hi = b'I' as u16;
    let r_lo = b'r' as u16;
    let r_hi = b'R' as u16;
    let dir_label = rb_dir_display_label(rb_dir);
    let mut local_reported: u64 = 0;

    loop {
        if shared.control.wait_if_paused_or_cancelled().0 {
            return None;
        }
        let name = find_entry_name(&find);
        if name.len() >= 3 && name[0] == dollar {
            let prefix = name[1];
            if prefix == r_lo || prefix == r_hi {
                r_list.push((
                    lowercase_u16_key(&name[2..]),
                    name,
                    find.dwFileAttributes,
                    find.dwReserved0,
                ));
            } else if prefix == i_lo || prefix == i_hi {
                i_map.insert(
                    lowercase_u16_key(&name[2..]),
                    (name, find.dwFileAttributes, find.dwReserved0),
                );
            }
        }
        if shared.is_publish_due() {
            let est = r_list.len().max(i_map.len()) as u64;
            if est > local_reported {
                shared
                    .files_total
                    .fetch_add(est - local_reported, Ordering::Relaxed);
                local_reported = est;
            }
            shared.maybe_publish_progress(TransferPhase::Scanning, || dir_label.clone(), false);
        }
        if unsafe { FindNextFileW(handle, &mut find) }.is_err() {
            break;
        }
    }

    let mut units = Vec::with_capacity(r_list.len() + i_map.len());
    for (key, r_name, r_attrs, r_tag) in r_list {
        let (i_path, i_meta) = match i_map.remove(&key) {
            Some((i_name, i_attrs, i_tag)) => {
                (Some(rb_dir.join_child(&i_name)), Some((i_attrs, i_tag)))
            }
            None => (None, None),
        };
        units.push(RecycleDeleteUnit {
            r_path: Some(rb_dir.join_child(&r_name)),
            r_meta: Some((r_attrs, r_tag)),
            i_path,
            i_meta,
        });
    }
    if !i_map.is_empty() {
        let mut orphans: Vec<(Vec<u16>, Vec<u16>, u32, u32)> = i_map
            .into_iter()
            .map(|(k, (n, a, t))| (k, n, a, t))
            .collect();
        orphans.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        for (_, i_name, i_attrs, i_tag) in orphans {
            units.push(RecycleDeleteUnit {
                r_path: None,
                r_meta: None,
                i_path: Some(rb_dir.join_child(&i_name)),
                i_meta: Some((i_attrs, i_tag)),
            });
        }
    }

    let final_est = units.len() as u64;
    if final_est > local_reported {
        shared
            .files_total
            .fetch_add(final_est - local_reported, Ordering::Relaxed);
    } else if local_reported > final_est {
        shared
            .files_total
            .fetch_sub(local_reported - final_est, Ordering::Relaxed);
    }
    Some(units)
}

fn delete_recycle_entry_fast(
    shared: &EmptyRecycleShared<'_>,
    path: &WidePath,
    known_meta: Option<(u32, u32)>,
    is_nested_child: bool,
) -> (ItemStatus, Option<String>) {
    if shared.control.wait_if_paused_or_cancelled().0 {
        return (ItemStatus::Cancelled, None);
    }
    let ext = path.to_extended_wide_z();
    let (attrs, is_dir, is_surrogate) = if let Some((attrs, reparse_tag)) = known_meta {
        let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
        let is_surrogate =
            (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 && is_name_surrogate_reparse(reparse_tag);
        (attrs, is_dir, is_surrogate)
    } else {
        let attrs = unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) };
        if attrs == INVALID_FILE_ATTRIBUTES {
            let code = unsafe { GetLastError() }.0.max(2) as i32;
            return (
                ItemStatus::Failed(code),
                Some(format!("Item not found: {}", path.display_name())),
            );
        }
        let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
        let is_surrogate = is_name_surrogate_path(path, attrs);
        (attrs, is_dir, is_surrogate)
    };

    // Re-verify live directory attributes right before descending into recycled subdirectories
    // so a TOCTOU swap to a junction or symlink cannot be traversed.
    let (attrs, is_dir, is_surrogate) = if is_dir && !is_surrogate && known_meta.is_some() {
        let fresh_attrs = unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) };
        if fresh_attrs == INVALID_FILE_ATTRIBUTES {
            let code = unsafe { GetLastError() }.0.max(2) as i32;
            return (
                ItemStatus::Failed(code),
                Some(format!("Item not found: {}", path.display_name())),
            );
        }
        let fresh_is_dir = (fresh_attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
        let fresh_is_surrogate = is_name_surrogate_path(path, fresh_attrs);
        (fresh_attrs, fresh_is_dir, fresh_is_surrogate)
    } else {
        (attrs, is_dir, is_surrogate)
    };

    if is_dir && !is_surrogate {
        let star = [b'*' as u16];
        let pat = path.join_child(&star).to_extended_wide_z();
        let mut find = WIN32_FIND_DATAW::default();
        let handle = match unsafe {
            FindFirstFileExW(
                PCWSTR(pat.as_ptr()),
                FindExInfoBasic,
                &mut find as *mut _ as *mut _,
                FindExSearchNameMatch,
                None,
                FIND_FIRST_EX_LARGE_FETCH,
            )
        } {
            Ok(h) if !h.is_invalid() => h,
            Ok(_) => {
                return remove_recycle_leaf_fast(
                    shared,
                    path,
                    &ext,
                    attrs,
                    is_dir,
                    is_nested_child,
                );
            }
            Err(e) => {
                return (
                    ItemStatus::Failed(e.code().0),
                    Some(format!(
                        "Could not inspect '{}': {}",
                        path.display_name(),
                        format_win32_error(e.code().0 as u32)
                    )),
                );
            }
        };

        let mut first_failure: Option<(ItemStatus, Option<String>)> = None;
        {
            let _fg = FindGuard(handle);
            loop {
                if shared.control.wait_if_paused_or_cancelled().0 {
                    return (ItemStatus::Cancelled, None);
                }
                let child_u16 = find_entry_name(&find);
                if !is_dot_or_dotdot(&child_u16) {
                    let child = path.join_child(&child_u16);
                    let child_meta = Some((find.dwFileAttributes, find.dwReserved0));
                    let (st, detail) = delete_recycle_entry_fast(shared, &child, child_meta, true);
                    if st == ItemStatus::Cancelled {
                        return (ItemStatus::Cancelled, None);
                    }
                    if st != ItemStatus::Completed && first_failure.is_none() {
                        first_failure = Some((st, detail));
                    }
                }
                if unsafe { FindNextFileW(handle, &mut find) }.is_err() {
                    let err = unsafe { GetLastError() };
                    if err != ERROR_NO_MORE_FILES && first_failure.is_none() {
                        first_failure = Some((
                            ItemStatus::Failed(err.0 as i32),
                            Some(format!(
                                "Could not finish enumerating '{}': {}",
                                path.display_name(),
                                format_win32_error(err.0)
                            )),
                        ));
                    }
                    break;
                }
            }
        }
        if let Some(fail) = first_failure {
            if is_nested_child {
                shared.maybe_publish_progress(
                    TransferPhase::Transferring,
                    || path.display_name(),
                    false,
                );
            }
            return fail;
        }
    }

    remove_recycle_leaf_fast(shared, path, &ext, attrs, is_dir, is_nested_child)
}

fn remove_recycle_leaf_fast(
    shared: &EmptyRecycleShared<'_>,
    path: &WidePath,
    ext: &[u16],
    attrs: u32,
    is_dir: bool,
    is_nested_child: bool,
) -> (ItemStatus, Option<String>) {
    loop {
        if shared.control.wait_if_paused_or_cancelled().0 {
            return (ItemStatus::Cancelled, None);
        }
        if (attrs & FILE_ATTRIBUTE_READONLY.0) != 0 {
            let cleared = attrs & !FILE_ATTRIBUTE_READONLY.0;
            let _ = unsafe {
                SetFileAttributesW(PCWSTR(ext.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(cleared))
            };
        }
        let res = unsafe {
            if is_dir {
                RemoveDirectoryW(PCWSTR(ext.as_ptr()))
            } else {
                DeleteFileW(PCWSTR(ext.as_ptr()))
            }
        };
        match res {
            Ok(()) => {
                if is_nested_child {
                    shared.maybe_publish_progress(
                        TransferPhase::Transferring,
                        || path.display_name(),
                        false,
                    );
                }
                return (ItemStatus::Completed, None);
            }
            Err(e) => {
                let code = e.code().0;
                if let Some(choice) = shared.ask_retry_if_locked(path, code) {
                    match choice {
                        LockedFileResolution::Retry => continue,
                        LockedFileResolution::Skip | LockedFileResolution::SkipAll => {
                            if is_nested_child {
                                shared.maybe_publish_progress(
                                    TransferPhase::Transferring,
                                    || path.display_name(),
                                    false,
                                );
                            }
                            return (ItemStatus::Skipped, None);
                        }
                        LockedFileResolution::Cancel => {
                            return (ItemStatus::Cancelled, None);
                        }
                    }
                }
                if is_nested_child {
                    shared.maybe_publish_progress(
                        TransferPhase::Transferring,
                        || path.display_name(),
                        false,
                    );
                }
                return (
                    ItemStatus::Failed(code),
                    Some(format!(
                        "Could not delete '{}': {}",
                        path.display_name(),
                        format_win32_error(code as u32)
                    )),
                );
            }
        }
    }
}

fn delete_companion_i_fast(
    path: &WidePath,
    known_meta: Option<(u32, u32)>,
) -> (ItemStatus, Option<String>) {
    let ext = path.to_extended_wide_z();
    let attrs = if let Some((attrs, _)) = known_meta {
        attrs
    } else {
        let a = unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) };
        if a == INVALID_FILE_ATTRIBUTES {
            let code = unsafe { GetLastError() }.0.max(2) as i32;
            if ((code as u32) & 0xFFFF) == ERROR_FILE_NOT_FOUND.0 {
                return (ItemStatus::Completed, None);
            }
            return (
                ItemStatus::Failed(code),
                Some(format!(
                    "Could not delete '{}': {}",
                    path.display_name(),
                    format_win32_error(code as u32)
                )),
            );
        }
        a
    };
    if (attrs & FILE_ATTRIBUTE_READONLY.0) != 0 {
        let cleared = attrs & !FILE_ATTRIBUTE_READONLY.0;
        let _ =
            unsafe { SetFileAttributesW(PCWSTR(ext.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(cleared)) };
    }
    let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
    let res = unsafe {
        if is_dir {
            RemoveDirectoryW(PCWSTR(ext.as_ptr()))
        } else {
            DeleteFileW(PCWSTR(ext.as_ptr()))
        }
    };
    match res {
        Ok(()) => (ItemStatus::Completed, None),
        Err(e) => {
            let code = e.code().0;
            if ((code as u32) & 0xFFFF) == ERROR_FILE_NOT_FOUND.0 {
                (ItemStatus::Completed, None)
            } else {
                (
                    ItemStatus::Failed(code),
                    Some(format!(
                        "Could not delete '{}': {}",
                        path.display_name(),
                        format_win32_error(code as u32)
                    )),
                )
            }
        }
    }
}

pub fn execute_empty_recycle_bin(
    req: &WriteRequest,
    control: &Arc<TransferControl>,
) -> WriteResult {
    if control.is_cancelled() {
        control.update_state(|s| s.phase = TransferPhase::Done);
        return WriteResult {
            operation_id: req.operation_id,
            verb: req.verb,
            outcomes: Vec::new(),
            aborted: true,
            affected_locations: Vec::new(),
            error_message: Some("Operation cancelled.".to_string()),
            completed_pairs: Vec::new(),
            archive_password_needed: None,
            recycle_vetoed: Vec::new(),
            merged_into_existing: false,
            child_problems: ChildProblems::default(),
            identities: Vec::new(),
            refusal: None,
        };
    }

    if let Some(rb_dirs) = crate::fs::recycle_bin::recycle_bin_user_dirs() {
        return execute_empty_recycle_bin_in_dirs(req, control, &rb_dirs, true);
    }

    control.update_state(|s| {
        s.phase = TransferPhase::Transferring;
        s.files_total = 1;
        s.current_item = "Emptying Recycle Bin…".to_string();
    });
    let owner = HWND(req.owner_hwnd as *mut _);
    let (outcomes, error_message) = match crate::fs::recycle_bin::empty_recycle_bin_sta(owner) {
        Ok(()) => (
            vec![ItemOutcome {
                source: "Recycle Bin".to_string(),
                destination: None,
                status: ItemStatus::Completed,
            }],
            None,
        ),
        Err(err) => (
            vec![ItemOutcome {
                source: "Recycle Bin".to_string(),
                destination: None,
                status: ItemStatus::Failed(-1),
            }],
            Some(err),
        ),
    };
    control.update_state(|s| {
        s.phase = TransferPhase::Done;
        s.files_done = s.files_total;
    });
    WriteResult {
        operation_id: req.operation_id,
        verb: req.verb,
        outcomes,
        aborted: false,
        affected_locations: Vec::new(),
        error_message,
        completed_pairs: Vec::new(),
        archive_password_needed: None,
        recycle_vetoed: Vec::new(),
        merged_into_existing: false,
        child_problems: ChildProblems::default(),
        identities: Vec::new(),
        refusal: None,
    }
}

pub fn execute_empty_recycle_bin_in_dirs(
    req: &WriteRequest,
    control: &Arc<TransferControl>,
    rb_dirs: &[WidePath],
    notify_shell: bool,
) -> WriteResult {
    const MAX_FAILURE_OUTCOME_SOURCES: usize = 256;

    if control.is_cancelled() {
        control.update_state(|s| s.phase = TransferPhase::Done);
        return WriteResult {
            operation_id: req.operation_id,
            verb: req.verb,
            outcomes: Vec::new(),
            aborted: true,
            affected_locations: Vec::new(),
            error_message: Some("Operation cancelled.".to_string()),
            completed_pairs: Vec::new(),
            archive_password_needed: None,
            recycle_vetoed: Vec::new(),
            merged_into_existing: false,
            child_problems: ChildProblems::default(),
            identities: Vec::new(),
            refusal: None,
        };
    }

    let shared = EmptyRecycleShared::new(control, req.owner_hwnd);

    let drive_units: Vec<Option<Vec<RecycleDeleteUnit>>> = if rb_dirs.len() <= 1 {
        rb_dirs
            .iter()
            .map(|dir| scan_recycle_dir_units(&shared, dir))
            .collect()
    } else {
        std::thread::scope(|scope| {
            let handles: Vec<_> = rb_dirs
                .iter()
                .map(|dir| scope.spawn(|| scan_recycle_dir_units(&shared, dir)))
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or(None))
                .collect()
        })
    };

    if drive_units.iter().any(Option::is_none) {
        shared.maybe_publish_progress(TransferPhase::Done, String::new, true);
        return WriteResult {
            operation_id: req.operation_id,
            verb: req.verb,
            outcomes: Vec::new(),
            aborted: true,
            affected_locations: Vec::new(),
            error_message: Some("Operation cancelled.".to_string()),
            completed_pairs: Vec::new(),
            archive_password_needed: None,
            recycle_vetoed: Vec::new(),
            merged_into_existing: false,
            child_problems: ChildProblems::default(),
            identities: Vec::new(),
            refusal: None,
        };
    }

    let drive_units: Vec<Vec<RecycleDeleteUnit>> = drive_units.into_iter().flatten().collect();
    let total_units: usize = drive_units.iter().map(Vec::len).sum();
    shared
        .files_total
        .store(total_units as u64, Ordering::Relaxed);

    let first_label = drive_units
        .iter()
        .find_map(|v| v.first())
        .map(unit_display_label)
        .unwrap_or_default();
    shared.maybe_publish_progress(TransferPhase::Transferring, || first_label, true);

    let chunks: Vec<&[RecycleDeleteUnit]> = drive_units
        .iter()
        .flat_map(|v| v.chunks(EMPTY_RECYCLE_CHUNK_SIZE))
        .collect();

    let mut total_ok = 0usize;
    let mut failed_skipped: Vec<ItemOutcome> = Vec::new();
    let mut first_error: Option<String> = None;
    let mut any_cancelled = false;

    if !chunks.is_empty() {
        let worker_count = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(4, 8)
            .min(chunks.len());
        let next_chunk = AtomicUsize::new(0);
        let detailed_failures = AtomicUsize::new(0);

        struct EmptyWorkerResult {
            ok_count: usize,
            failed_skipped: Vec<ItemOutcome>,
            first_error: Option<String>,
            cancelled: bool,
        }

        let worker_results: Vec<EmptyWorkerResult> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..worker_count)
                .map(|_| {
                    scope.spawn(|| {
                        let mut ok_count = 0usize;
                        let mut local_failed = Vec::new();
                        let mut local_err: Option<String> = None;
                        let mut worker_cancelled = false;

                        loop {
                            if shared.control.wait_if_paused_or_cancelled().0 {
                                worker_cancelled = true;
                                break;
                            }
                            let c_idx = next_chunk.fetch_add(1, Ordering::Relaxed);
                            let Some(chunk) = chunks.get(c_idx).copied() else {
                                break;
                            };

                            // Sub-pass 1: delete $R* payloads contiguously within the chunk.
                            let mut sub1: Vec<(usize, ItemStatus, Option<String>)> =
                                Vec::with_capacity(chunk.len());
                            let mut chunk_cancelled = false;
                            for (local_idx, unit) in chunk.iter().enumerate() {
                                if shared.control.wait_if_paused_or_cancelled().0 {
                                    chunk_cancelled = true;
                                    break;
                                }
                                if let Some(ref rp) = unit.r_path {
                                    let (st, detail) =
                                        delete_recycle_entry_fast(&shared, rp, unit.r_meta, false);
                                    if st == ItemStatus::Cancelled {
                                        chunk_cancelled = true;
                                        break;
                                    }
                                    sub1.push((local_idx, st, detail));
                                } else {
                                    sub1.push((local_idx, ItemStatus::Completed, None));
                                }
                            }

                            // Sub-pass 2: clean up companion $I* metadata contiguously.
                            for (local_idx, r_st, r_detail) in sub1 {
                                let unit = &chunk[local_idx];
                                let mut cached_label = if shared.is_publish_due() {
                                    Some(unit_display_label(unit))
                                } else {
                                    None
                                };

                                let (final_st, final_detail) = if r_st == ItemStatus::Completed {
                                    if let Some(ref ip) = unit.i_path {
                                        if unit.r_path.is_some() {
                                            delete_companion_i_fast(ip, unit.i_meta)
                                        } else if shared.control.wait_if_paused_or_cancelled().0 {
                                            chunk_cancelled = true;
                                            break;
                                        } else {
                                            let (i_st, i_detail) = delete_recycle_entry_fast(
                                                &shared,
                                                ip,
                                                unit.i_meta,
                                                false,
                                            );
                                            match i_st {
                                                ItemStatus::Failed(code)
                                                    if ((code as u32) & 0xFFFF)
                                                        == ERROR_FILE_NOT_FOUND.0 =>
                                                {
                                                    (ItemStatus::Completed, None)
                                                }
                                                other => (other, i_detail),
                                            }
                                        }
                                    } else {
                                        (ItemStatus::Completed, None)
                                    }
                                } else {
                                    (r_st, r_detail)
                                };

                                if final_st == ItemStatus::Cancelled {
                                    chunk_cancelled = true;
                                    break;
                                }

                                if final_st == ItemStatus::Completed {
                                    ok_count += 1;
                                } else {
                                    if local_err.is_none()
                                        && let Some(d) = final_detail
                                    {
                                        local_err = Some(d);
                                    }
                                    let src_label = if detailed_failures
                                        .fetch_add(1, Ordering::Relaxed)
                                        < MAX_FAILURE_OUTCOME_SOURCES
                                    {
                                        cached_label
                                            .take()
                                            .unwrap_or_else(|| unit_display_label(unit))
                                    } else {
                                        String::new()
                                    };
                                    local_failed.push(ItemOutcome {
                                        source: src_label,
                                        destination: None,
                                        status: final_st,
                                    });
                                }

                                shared.files_done.fetch_add(1, Ordering::Relaxed);
                                if let Some(disp) = cached_label {
                                    shared.maybe_publish_progress(
                                        TransferPhase::Transferring,
                                        || disp,
                                        false,
                                    );
                                } else if shared.is_publish_due() {
                                    shared.maybe_publish_progress(
                                        TransferPhase::Transferring,
                                        String::new,
                                        false,
                                    );
                                }
                            }

                            if chunk_cancelled {
                                worker_cancelled = true;
                                break;
                            }
                        }

                        EmptyWorkerResult {
                            ok_count,
                            failed_skipped: local_failed,
                            first_error: local_err,
                            cancelled: worker_cancelled,
                        }
                    })
                })
                .collect();

            handles
                .into_iter()
                .map(|h| {
                    h.join().unwrap_or(EmptyWorkerResult {
                        ok_count: 0,
                        failed_skipped: Vec::new(),
                        first_error: Some("Recycle Bin worker panicked.".to_string()),
                        cancelled: false,
                    })
                })
                .collect()
        });

        for wr in worker_results {
            total_ok += wr.ok_count;
            failed_skipped.extend(wr.failed_skipped);
            if first_error.is_none() {
                first_error = wr.first_error;
            }
            if wr.cancelled {
                any_cancelled = true;
            }
        }
    }

    let aborted = control.is_cancelled() || any_cancelled;
    let total_cancelled = if aborted {
        total_units.saturating_sub(total_ok + failed_skipped.len())
    } else {
        0
    };
    let mut outcomes = Vec::with_capacity(total_ok + failed_skipped.len() + total_cancelled);
    outcomes.resize_with(total_ok, || ItemOutcome {
        source: String::new(),
        destination: None,
        status: ItemStatus::Completed,
    });
    outcomes.extend(failed_skipped);
    let final_len = outcomes.len() + total_cancelled;
    outcomes.resize_with(final_len, || ItemOutcome {
        source: String::new(),
        destination: None,
        status: ItemStatus::Cancelled,
    });

    if notify_shell && (total_ok > 0 || total_units == 0) {
        crate::fs::recycle_bin::notify_recycle_bin_changed();
    }

    if aborted && first_error.is_none() {
        first_error = Some("Operation cancelled.".to_string());
    }
    shared.maybe_publish_progress(TransferPhase::Done, String::new, true);

    WriteResult {
        operation_id: req.operation_id,
        verb: req.verb,
        outcomes,
        aborted,
        affected_locations: Vec::new(),
        error_message: first_error,
        completed_pairs: Vec::new(),
        archive_password_needed: None,
        recycle_vetoed: Vec::new(),
        merged_into_existing: false,
        child_problems: ChildProblems::default(),
        identities: Vec::new(),
        refusal: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn make_req(
        verb: WriteVerb,
        sources: Vec<WidePath>,
        dest: &Path,
        rename_on_collision: bool,
    ) -> WriteRequest {
        WriteRequest {
            operation_id: 1,
            verb,
            sources,
            destination: Some(WidePath::from_os_str(dest.as_os_str())),
            rename_on_collision,
            owner_hwnd: 0,
            password: None,
            expected_ids: None,
            targets: Vec::new(),
            check: StepCheck::None,
        }
    }

    #[test]
    fn unique_copy_name_increments_cleanly() {
        let root = std::env::temp_dir().join(format!("lc-xfer-uniq-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let dest = WidePath::from_os_str(root.as_os_str());

        std::fs::write(root.join("hello.txt"), b"1").unwrap();
        let p1 = suggest_unique_copy_name(&dest, "hello.txt", false);
        assert_eq!(p1.display_name(), "hello - Copy.txt");
        std::fs::write(root.join("hello - Copy.txt"), b"2").unwrap();
        let p2 = suggest_unique_copy_name(&dest, "hello.txt", false);
        assert_eq!(p2.display_name(), "hello - Copy (2).txt");

        std::fs::create_dir_all(root.join("sub.v1")).unwrap();
        let d1 = suggest_unique_copy_name(&dest, "sub.v1", true);
        assert_eq!(d1.display_name(), "sub.v1 - Copy");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn native_copy_large_file_preserves_bytes_and_mtime() {
        let root = std::env::temp_dir().join(format!("lc-xfer-big-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();

        let src_file = src_dir.join("large.bin");
        let data: Vec<u8> = (0..(6 * 1024 * 1024 + 123))
            .map(|i| (i % 251) as u8)
            .collect();
        std::fs::write(&src_file, &data).unwrap();
        let src_meta = std::fs::metadata(&src_file).unwrap();

        let ctrl = TransferControl::new(
            WriteVerb::Copy,
            src_dir.to_string_lossy().into_owned(),
            dst_dir.to_string_lossy().into_owned(),
        );
        let req = make_req(
            WriteVerb::Copy,
            vec![WidePath::from_os_str(src_file.as_os_str())],
            &dst_dir,
            false,
        );
        let res = execute_native_transfer(&req, &ctrl);
        assert!(!res.aborted, "err={:?}", res.error_message);
        assert_eq!(res.summary_counts().0, 1);

        let dst_file = dst_dir.join("large.bin");
        assert_eq!(std::fs::read(&dst_file).unwrap(), data);
        let dst_meta = std::fs::metadata(&dst_file).unwrap();
        assert_eq!(src_meta.modified().unwrap(), dst_meta.modified().unwrap());
        let snap = ctrl.snapshot();
        assert_eq!(snap.phase, TransferPhase::Done);
        assert_eq!(snap.bytes_done, data.len() as u64);
        assert_eq!(snap.bytes_total, data.len() as u64);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn native_recursive_dir_copy_and_move() {
        let root = std::env::temp_dir().join(format!("lc-xfer-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src_dir = root.join("src").join("tree");
        let nested = src_dir.join("inner");
        let dst_dir = root.join("dst");
        let move_dir = root.join("moved");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        std::fs::create_dir_all(&move_dir).unwrap();
        std::fs::write(src_dir.join("a.txt"), b"alpha").unwrap();
        std::fs::write(nested.join("b.txt"), b"beta").unwrap();

        let ctrl = TransferControl::new(WriteVerb::Copy, String::new(), String::new());
        let res = execute_native_transfer(
            &make_req(
                WriteVerb::Copy,
                vec![WidePath::from_os_str(src_dir.as_os_str())],
                &dst_dir,
                false,
            ),
            &ctrl,
        );
        assert_eq!(res.summary_counts().0, 1);
        assert_eq!(
            std::fs::read(dst_dir.join("tree").join("a.txt")).unwrap(),
            b"alpha"
        );
        assert_eq!(
            std::fs::read(dst_dir.join("tree").join("inner").join("b.txt")).unwrap(),
            b"beta"
        );

        let ctrl_m = TransferControl::new(WriteVerb::Move, String::new(), String::new());
        let res_m = execute_native_transfer(
            &make_req(
                WriteVerb::Move,
                vec![WidePath::from_os_str(src_dir.as_os_str())],
                &move_dir,
                false,
            ),
            &ctrl_m,
        );
        assert_eq!(res_m.summary_counts().0, 1);
        assert!(!src_dir.exists());
        assert_eq!(
            std::fs::read(move_dir.join("tree").join("inner").join("b.txt")).unwrap(),
            b"beta"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn native_copy_pause_resume_and_cancel_cleans_partial() {
        let root = std::env::temp_dir().join(format!("lc-xfer-pause-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();

        let src_file = src_dir.join("pause_test.bin");
        std::fs::write(&src_file, vec![42u8; 5 * 1024 * 1024]).unwrap();

        // Pause -> Resume completes cleanly
        let ctrl = TransferControl::new(WriteVerb::Copy, String::new(), String::new());
        ctrl.set_paused(true);
        let req = make_req(
            WriteVerb::Copy,
            vec![WidePath::from_os_str(src_file.as_os_str())],
            &dst_dir,
            false,
        );
        let ctrl_w = Arc::clone(&ctrl);
        let h = std::thread::spawn(move || execute_native_transfer(&req, &ctrl_w));
        std::thread::sleep(Duration::from_millis(80));
        assert!(
            !h.is_finished(),
            "paused transfer should wait until resumed"
        );
        assert_eq!(ctrl.snapshot().phase, TransferPhase::Paused);
        ctrl.set_paused(false);
        let res = h.join().unwrap();
        assert!(!res.aborted);
        assert!(dst_dir.join("pause_test.bin").exists());

        // Cancel while paused unblocks immediately and leaves no partial destination file
        let dst_dir2 = root.join("dst2");
        std::fs::create_dir_all(&dst_dir2).unwrap();
        let ctrl2 = TransferControl::new(WriteVerb::Copy, String::new(), String::new());
        ctrl2.set_paused(true);
        let req2 = make_req(
            WriteVerb::Copy,
            vec![WidePath::from_os_str(src_file.as_os_str())],
            &dst_dir2,
            false,
        );
        let ctrl2_w = Arc::clone(&ctrl2);
        let h2 = std::thread::spawn(move || execute_native_transfer(&req2, &ctrl2_w));
        std::thread::sleep(Duration::from_millis(60));
        ctrl2.request_cancel();
        let res2 = h2.join().unwrap();
        assert!(res2.aborted);
        assert_eq!(res2.outcomes[0].status, ItemStatus::Cancelled);
        assert!(!dst_dir2.join("pause_test.bin").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn native_conflict_skip_replace_and_keep_both() {
        let root = std::env::temp_dir().join(format!("lc-xfer-conf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();

        let src_file = src_dir.join("doc.txt");
        let dst_file = dst_dir.join("doc.txt");
        std::fs::write(&src_file, b"new-content").unwrap();
        std::fs::write(&dst_file, b"old-content").unwrap();

        // Simulate interactive owner hwnd (non-null sentinel; won't receive WM since thread answers)
        let dummy_owner = 1isize;
        let run_with_choice = |res_choice: ConflictResolution| -> WriteResult {
            let ctrl = TransferControl::new(WriteVerb::Copy, String::new(), String::new());
            let mut req = make_req(
                WriteVerb::Copy,
                vec![WidePath::from_os_str(src_file.as_os_str())],
                &dst_dir,
                false,
            );
            req.owner_hwnd = dummy_owner;
            let ctrl_w = Arc::clone(&ctrl);
            let h = std::thread::spawn(move || execute_native_transfer(&req, &ctrl_w));
            while ctrl.take_pending_conflict().is_none() && !h.is_finished() {
                std::thread::sleep(Duration::from_millis(5));
            }
            ctrl.resolve_conflict(ConflictDecision {
                resolution: res_choice,
                apply_all: false,
            });
            h.join().unwrap()
        };

        let r_skip = run_with_choice(ConflictResolution::Skip);
        assert_eq!(r_skip.outcomes[0].status, ItemStatus::Skipped);
        assert_eq!(std::fs::read(&dst_file).unwrap(), b"old-content");

        let r_keep = run_with_choice(ConflictResolution::KeepBoth);
        assert_eq!(r_keep.outcomes[0].status, ItemStatus::Completed);
        assert_eq!(std::fs::read(&dst_file).unwrap(), b"old-content");
        assert_eq!(
            std::fs::read(dst_dir.join("doc - Copy.txt")).unwrap(),
            b"new-content"
        );

        let r_rep = run_with_choice(ConflictResolution::Replace);
        assert_eq!(r_rep.outcomes[0].status, ItemStatus::Completed);
        assert_eq!(std::fs::read(&dst_file).unwrap(), b"new-content");

        let r_can = run_with_choice(ConflictResolution::Cancel);
        assert!(r_can.aborted);
        assert_eq!(r_can.outcomes[0].status, ItemStatus::Cancelled);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn aud001_replace_cancel_preserves_destination_content_attrs_mtime_and_cleans_stage() {
        let root = std::env::temp_dir().join(format!("lc-aud001-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();

        let src_file = src_dir.join("payload.bin");
        let dst_file = dst_dir.join("payload.bin");
        std::fs::write(&src_file, vec![0xABu8; 8 * 1024 * 1024]).unwrap();
        std::fs::write(&dst_file, b"precious-existing-destination").unwrap();

        // Mark destination readonly + hidden and set an explicit old mtime
        let dst_wp = WidePath::from_os_str(dst_file.as_os_str());
        let dst_ext = dst_wp.to_extended_wide_z();
        unsafe {
            SetFileAttributesW(
                PCWSTR(dst_ext.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(FILE_ATTRIBUTE_READONLY.0 | FILE_ATTRIBUTE_HIDDEN.0),
            )
            .unwrap();
        }
        let before_meta = std::fs::metadata(&dst_file).unwrap();
        let before_mtime = before_meta.modified().unwrap();
        let before_attrs = unsafe { GetFileAttributesW(PCWSTR(dst_ext.as_ptr())) };

        let ctrl = TransferControl::new(WriteVerb::Copy, String::new(), String::new());
        let mut req = make_req(
            WriteVerb::Copy,
            vec![WidePath::from_os_str(src_file.as_os_str())],
            &dst_dir,
            false,
        );
        req.owner_hwnd = 1;
        let ctrl_w = Arc::clone(&ctrl);
        let h = std::thread::spawn(move || execute_native_transfer(&req, &ctrl_w));

        while ctrl.take_pending_conflict().is_none() && !h.is_finished() {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Pause before resolving Replace so we reliably cancel during staging
        ctrl.set_paused(true);
        ctrl.resolve_conflict(ConflictDecision {
            resolution: ConflictResolution::Replace,
            apply_all: false,
        });
        std::thread::sleep(Duration::from_millis(50));
        ctrl.request_cancel();
        let res = h.join().unwrap();

        assert!(res.aborted);
        assert_eq!(res.outcomes[0].status, ItemStatus::Cancelled);
        assert!(res.outcomes[0].destination.is_none());
        assert_eq!(
            std::fs::read(&dst_file).unwrap(),
            b"precious-existing-destination"
        );
        assert_eq!(
            unsafe { GetFileAttributesW(PCWSTR(dst_ext.as_ptr())) },
            before_attrs
        );
        assert_eq!(
            std::fs::metadata(&dst_file).unwrap().modified().unwrap(),
            before_mtime
        );

        let leftover_stage: Vec<_> = std::fs::read_dir(&dst_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".lc-stage-"))
            .collect();
        assert!(
            leftover_stage.is_empty(),
            "leftover staging files: {leftover_stage:?}"
        );

        unsafe {
            let _ = SetFileAttributesW(
                PCWSTR(dst_ext.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(FILE_ATTRIBUTE_NORMAL.0),
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn aud001_replace_refuses_file_dir_mismatch_and_identity_change() {
        let root = std::env::temp_dir().join(format!("lc-aud001-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();

        // 1. File -> existing directory Replace must fail cleanly without deleting dir or sentinel
        let src_file = src_dir.join("collide");
        let dst_sub = dst_dir.join("collide");
        let sentinel = dst_sub.join("keep.txt");
        std::fs::write(&src_file, b"file-bytes").unwrap();
        std::fs::create_dir_all(&dst_sub).unwrap();
        std::fs::write(&sentinel, b"dir-sentinel").unwrap();

        let ctrl = TransferControl::new(WriteVerb::Copy, String::new(), String::new());
        let res = execute_native_transfer(
            &make_req(
                WriteVerb::Copy,
                vec![WidePath::from_os_str(src_file.as_os_str())],
                &dst_dir,
                false,
            ),
            &ctrl,
        );
        assert!(matches!(res.outcomes[0].status, ItemStatus::Failed(_)));
        assert!(dst_sub.is_dir());
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"dir-sentinel");

        // Same-volume Move file -> existing directory Replace must also refuse cleanly
        let ctrl_mv = TransferControl::new(WriteVerb::Move, String::new(), String::new());
        let res_mv = execute_native_transfer(
            &make_req(
                WriteVerb::Move,
                vec![WidePath::from_os_str(src_file.as_os_str())],
                &dst_dir,
                false,
            ),
            &ctrl_mv,
        );
        assert!(matches!(res_mv.outcomes[0].status, ItemStatus::Failed(_)));
        assert!(src_file.exists());
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"dir-sentinel");

        // 2. Destination identity changed after conflict prompt -> refuse commit (Copy & Move)
        let f_src = src_dir.join("id_test.txt");
        let f_dst = dst_dir.join("id_test.txt");
        std::fs::write(&f_src, b"new-payload").unwrap();
        std::fs::write(&f_dst, b"v1").unwrap();

        let ctrl2 = TransferControl::new(WriteVerb::Copy, String::new(), String::new());
        let mut req2 = make_req(
            WriteVerb::Copy,
            vec![WidePath::from_os_str(f_src.as_os_str())],
            &dst_dir,
            false,
        );
        req2.owner_hwnd = 1;
        let ctrl2_w = Arc::clone(&ctrl2);
        let h2 = std::thread::spawn(move || execute_native_transfer(&req2, &ctrl2_w));
        while ctrl2.take_pending_conflict().is_none() && !h2.is_finished() {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Replace target concurrently before confirmation resolves
        std::fs::remove_file(&f_dst).unwrap();
        std::fs::write(&f_dst, b"v2-concurrent").unwrap();
        ctrl2.resolve_conflict(ConflictDecision {
            resolution: ConflictResolution::Replace,
            apply_all: false,
        });
        let res2 = h2.join().unwrap();
        assert!(matches!(res2.outcomes[0].status, ItemStatus::Failed(_)));
        assert_eq!(std::fs::read(&f_dst).unwrap(), b"v2-concurrent");

        // Same-volume Move with identity change during prompt
        let ctrl3 = TransferControl::new(WriteVerb::Move, String::new(), String::new());
        let mut req3 = make_req(
            WriteVerb::Move,
            vec![WidePath::from_os_str(f_src.as_os_str())],
            &dst_dir,
            false,
        );
        req3.owner_hwnd = 1;
        let ctrl3_w = Arc::clone(&ctrl3);
        let h3 = std::thread::spawn(move || execute_native_transfer(&req3, &ctrl3_w));
        while ctrl3.take_pending_conflict().is_none() && !h3.is_finished() {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::fs::remove_file(&f_dst).unwrap();
        std::fs::write(&f_dst, b"v3-concurrent").unwrap();
        ctrl3.resolve_conflict(ConflictDecision {
            resolution: ConflictResolution::Replace,
            apply_all: false,
        });
        let res3 = h3.join().unwrap();
        assert!(matches!(res3.outcomes[0].status, ItemStatus::Failed(_)));
        assert_eq!(std::fs::read(&f_dst).unwrap(), b"v3-concurrent");
        assert!(f_src.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn aud001_concurrent_target_creation_does_not_clobber() {
        let root = std::env::temp_dir().join(format!("lc-aud001-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();

        let src_file = src_dir.join("race.bin");
        let dst_file = dst_dir.join("race.bin");
        std::fs::write(&src_file, vec![0x55u8; 6 * 1024 * 1024]).unwrap();

        let ctrl = TransferControl::new(WriteVerb::Copy, String::new(), String::new());
        ctrl.pause_before_commit.store(true, Ordering::Release);
        let mut req = make_req(
            WriteVerb::Copy,
            vec![WidePath::from_os_str(src_file.as_os_str())],
            &dst_dir,
            false,
        );
        req.owner_hwnd = 1;
        let ctrl_w = Arc::clone(&ctrl);
        let h = std::thread::spawn(move || execute_native_transfer(&req, &ctrl_w));

        while !ctrl.is_paused() && !h.is_finished() {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(ctrl.is_paused(), "expected pause_before_commit to trigger");
        std::fs::write(&dst_file, b"appeared-concurrently").unwrap();
        ctrl.set_paused(false);

        while ctrl.take_pending_conflict().is_none() && !h.is_finished() {
            std::thread::sleep(Duration::from_millis(5));
        }
        ctrl.resolve_conflict(ConflictDecision {
            resolution: ConflictResolution::KeepBoth,
            apply_all: false,
        });
        let res = h.join().unwrap();
        assert_eq!(res.outcomes[0].status, ItemStatus::Completed);
        assert_eq!(std::fs::read(&dst_file).unwrap(), b"appeared-concurrently");
        let renamed_dst = dst_dir.join("race - Copy.bin");
        assert!(renamed_dst.exists());
        assert_eq!(
            res.outcomes[0].destination.as_deref(),
            Some(renamed_dst.to_string_lossy().as_ref())
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn aud002_move_cleanup_failure_reparse_refusal_and_dir_conflicts() {
        let root = std::env::temp_dir().join(format!("lc-aud002-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        let sentinel_dir = root.join("sentinel");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        std::fs::create_dir_all(&sentinel_dir).unwrap();
        std::fs::write(sentinel_dir.join("keep.txt"), b"sentinel").unwrap();

        // 1. Reparse point copy must be refused (never dereferenced/copied)
        let junction = src_dir.join("link_to_sentinel");
        let mk = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction.to_string_lossy(),
                &sentinel_dir.to_string_lossy(),
            ])
            .output()
            .unwrap();
        assert!(mk.status.success(), "mklink /J failed");

        let ctrl_rep = TransferControl::new(WriteVerb::Copy, String::new(), String::new());
        let res_rep = execute_native_transfer(
            &make_req(
                WriteVerb::Copy,
                vec![WidePath::from_os_str(junction.as_os_str())],
                &dst_dir,
                false,
            ),
            &ctrl_rep,
        );
        // Not "access denied", which would offer to try again as administrator.
        assert_eq!(res_rep.outcomes[0].status, REFUSED);
        assert!(!dst_dir.join("link_to_sentinel").exists());
        assert_eq!(
            std::fs::read(sentinel_dir.join("keep.txt")).unwrap(),
            b"sentinel"
        );

        // 2. Existing destination dir conflict in copy_entry_recursive (Skip / KeepBoth / Replace merge)
        let tree_src = src_dir.join("tree");
        let tree_dst = dst_dir.join("tree");
        std::fs::create_dir_all(&tree_src).unwrap();
        std::fs::create_dir_all(&tree_dst).unwrap();
        std::fs::write(tree_src.join("new.txt"), b"new").unwrap();
        std::fs::write(tree_dst.join("existing.txt"), b"existing").unwrap();

        let run_dir_copy = |choice: ConflictResolution| -> WriteResult {
            let ctrl = TransferControl::new(WriteVerb::Copy, String::new(), String::new());
            let mut req = make_req(
                WriteVerb::Copy,
                vec![WidePath::from_os_str(tree_src.as_os_str())],
                &dst_dir,
                false,
            );
            req.owner_hwnd = 1;
            let ctrl_w = Arc::clone(&ctrl);
            let h = std::thread::spawn(move || execute_native_transfer(&req, &ctrl_w));
            while ctrl.take_pending_conflict().is_none() && !h.is_finished() {
                std::thread::sleep(Duration::from_millis(5));
            }
            ctrl.resolve_conflict(ConflictDecision {
                resolution: choice,
                apply_all: false,
            });
            h.join().unwrap()
        };

        let r_skip = run_dir_copy(ConflictResolution::Skip);
        assert_eq!(r_skip.outcomes[0].status, ItemStatus::Skipped);
        assert!(!tree_dst.join("new.txt").exists());
        assert!(tree_dst.join("existing.txt").exists());

        let r_keep = run_dir_copy(ConflictResolution::KeepBoth);
        assert_eq!(r_keep.outcomes[0].status, ItemStatus::Completed);
        let tree_copy = dst_dir.join("tree - Copy");
        assert_eq!(
            r_keep.outcomes[0].destination.as_deref(),
            Some(tree_copy.to_string_lossy().as_ref())
        );
        assert_eq!(std::fs::read(tree_copy.join("new.txt")).unwrap(), b"new");
        assert!(tree_dst.join("existing.txt").exists());

        let r_merge = run_dir_copy(ConflictResolution::Replace);
        assert_eq!(r_merge.outcomes[0].status, ItemStatus::Completed);
        assert_eq!(
            std::fs::read(tree_dst.join("existing.txt")).unwrap(),
            b"existing"
        );
        assert_eq!(std::fs::read(tree_dst.join("new.txt")).unwrap(), b"new");

        // 3. Move cleanup failure when leaf source DeleteFileW fails (locked without FILE_SHARE_DELETE)
        let mv_src = src_dir.join("locked_tree");
        let mv_dst = dst_dir.join("locked_tree");
        std::fs::create_dir_all(&mv_src).unwrap();
        std::fs::create_dir_all(&mv_dst).unwrap();
        let locked_file = mv_src.join("locked.txt");
        std::fs::write(&locked_file, b"cannot-delete-me").unwrap();

        let locked_wp = WidePath::from_os_str(locked_file.as_os_str());
        let locked_ext = locked_wp.to_extended_wide_z();
        let lock_handle = unsafe {
            CreateFileW(
                PCWSTR(locked_ext.as_ptr()),
                FILE_GENERIC_READ.0,
                FILE_SHARE_READ, // no FILE_SHARE_DELETE!
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .unwrap()
        };
        let _lock_guard = HandleGuard(lock_handle);

        let ctrl_fail = TransferControl::new(WriteVerb::Move, String::new(), String::new());
        let mut ctx_fail = TransferCtx::new(&ctrl_fail, HWND::default(), false);
        let (st_fail, dst_fail, detail_fail) = ctx_fail.copy_entry_recursive(
            &WidePath::from_os_str(mv_src.as_os_str()),
            &WidePath::from_os_str(dst_dir.as_os_str()),
            true,
            true,
            true,
        );
        assert!(
            matches!(st_fail, ItemStatus::Failed(_)),
            "expected Failed when DeleteFileW failed, got {st_fail:?}"
        );
        assert!(dst_fail.is_none());
        assert!(
            detail_fail
                .as_deref()
                .is_some_and(|m| m.contains("Copied to destination, but could not remove source")),
            "unexpected detail: {detail_fail:?}"
        );
        assert!(locked_file.exists());
        assert!(mv_dst.join("locked.txt").exists());

        drop(_lock_guard);

        // Also verify full execute_native_transfer directory merge-move when source locks mid-transfer
        let mv_src2 = src_dir.join("locked_tree2");
        let mv_dst2 = dst_dir.join("locked_tree2");
        std::fs::create_dir_all(&mv_src2).unwrap();
        std::fs::create_dir_all(&mv_dst2).unwrap();
        let locked_file2 = mv_src2.join("locked2.txt");
        std::fs::write(&locked_file2, b"lock-mid-transfer").unwrap();

        // On one volume the file is renamed, so nothing is copied before the lock is noticed.
        let ctrl_fail2 = TransferControl::new(WriteVerb::Move, String::new(), String::new());
        ctrl_fail2.other_volume.store(true, Ordering::Release);
        ctrl_fail2
            .pause_before_commit
            .store(true, Ordering::Release);
        let req_fail2 = make_req(
            WriteVerb::Move,
            vec![WidePath::from_os_str(mv_src2.as_os_str())],
            &dst_dir,
            false,
        );
        let ctrl_fail2_w = Arc::clone(&ctrl_fail2);
        let h_fail2 =
            std::thread::spawn(move || execute_native_transfer(&req_fail2, &ctrl_fail2_w));
        while !ctrl_fail2.is_paused() && !h_fail2.is_finished() {
            std::thread::sleep(Duration::from_millis(2));
        }
        let locked_wp2 = WidePath::from_os_str(locked_file2.as_os_str());
        let locked_ext2 = locked_wp2.to_extended_wide_z();
        let lock_handle2 = unsafe {
            CreateFileW(
                PCWSTR(locked_ext2.as_ptr()),
                FILE_GENERIC_READ.0,
                FILE_SHARE_READ, // no FILE_SHARE_DELETE!
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .unwrap()
        };
        let _lock_guard2 = HandleGuard(lock_handle2);
        ctrl_fail2.set_paused(false);
        let res_fail = h_fail2.join().unwrap();

        assert!(
            matches!(res_fail.outcomes[0].status, ItemStatus::Failed(_)),
            "expected Failed when DeleteFileW failed, got {:?}",
            res_fail.outcomes[0].status
        );
        assert!(res_fail.outcomes[0].destination.is_none());
        assert!(
            res_fail
                .error_message
                .as_deref()
                .is_some_and(|m| m.contains("Copied to destination, but could not remove source")),
            "unexpected error_message: {:?}",
            res_fail.error_message
        );
        assert!(locked_file2.exists());
        assert!(!crate::shell::ops_sta::should_acknowledge_ole_move(
            &res_fail
        ));

        drop(_lock_guard2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reparse_surrogate_classification_allows_cloud_blocks_symlinks() {
        // Cloud placeholder tags (OneDrive Files On-Demand) do NOT have bit 0x2000_0000
        assert!(!is_name_surrogate_reparse(0x9000_001A)); // IO_REPARSE_TAG_CLOUD
        assert!(!is_name_surrogate_reparse(0x9000_101A)); // IO_REPARSE_TAG_CLOUD_1
        assert!(!is_name_surrogate_reparse(0x8000_0013)); // IO_REPARSE_TAG_DEDUP
        assert!(!is_name_surrogate_reparse(0));
        // Mount points / junctions and symlinks DO have bit 0x2000_0000
        assert!(is_name_surrogate_reparse(0xA000_0003)); // IO_REPARSE_TAG_MOUNT_POINT
        assert!(is_name_surrogate_reparse(0xA000_000C)); // IO_REPARSE_TAG_SYMLINK
    }

    #[test]
    fn folder_merge_apply_all_does_not_auto_overwrite_nested_files() {
        let root = std::env::temp_dir().join(format!("lc-xfer-fmerge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src_dir = root.join("src").join("bundle");
        let dst_parent = root.join("dst");
        let dst_dir = dst_parent.join("bundle");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        std::fs::write(src_dir.join("inner.txt"), b"from-src").unwrap();
        std::fs::write(dst_dir.join("inner.txt"), b"keep-dst").unwrap();

        let ctrl = TransferControl::new(WriteVerb::Copy, String::new(), String::new());
        let mut req = make_req(
            WriteVerb::Copy,
            vec![WidePath::from_os_str(src_dir.as_os_str())],
            &dst_parent,
            false,
        );
        req.owner_hwnd = 1;
        let ctrl_w = Arc::clone(&ctrl);
        let h = std::thread::spawn(move || execute_native_transfer(&req, &ctrl_w));

        // 1st prompt must be the folder merge prompt (is_folder_merge == true)
        let first_prompt = loop {
            if let Some(p) = ctrl.take_pending_conflict() {
                break p;
            }
            assert!(!h.is_finished(), "expected folder merge conflict prompt");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(first_prompt.is_folder_merge);
        // Respond Replace (Merge) WITH apply_all = true
        ctrl.resolve_conflict(ConflictDecision {
            resolution: ConflictResolution::Replace,
            apply_all: true,
        });

        // 2nd prompt MUST still fire for inner.txt (is_folder_merge == false)!
        let second_prompt = loop {
            if let Some(p) = ctrl.take_pending_conflict() {
                break p;
            }
            assert!(
                !h.is_finished(),
                "nested file collision was silently overwritten!"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(!second_prompt.is_folder_merge);
        assert_eq!(second_prompt.file_name, "inner.txt");
        ctrl.resolve_conflict(ConflictDecision {
            resolution: ConflictResolution::Skip,
            apply_all: false,
        });

        let res = h.join().unwrap();
        assert!(!res.aborted);
        assert_eq!(
            std::fs::read(dst_dir.join("inner.txt")).unwrap(),
            b"keep-dst"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn locked_file_interactive_retry_recovers_after_unlock() {
        let root = std::env::temp_dir().join(format!("lc-xfer-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let locked_file = root.join("busy.txt");
        std::fs::write(&locked_file, b"locked").unwrap();

        let locked_wp = WidePath::from_os_str(locked_file.as_os_str());
        let locked_ext = locked_wp.to_extended_wide_z();
        let lock_h = unsafe {
            CreateFileW(
                PCWSTR(locked_ext.as_ptr()),
                FILE_GENERIC_READ.0,
                FILE_SHARE_READ, // blocks DeleteFileW with ERROR_SHARING_VIOLATION
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .unwrap()
        };
        let mut lock_guard = Some(HandleGuard(lock_h));

        let ctrl = TransferControl::new(WriteVerb::PermanentDelete, String::new(), String::new());
        let req = WriteRequest {
            operation_id: 7,
            verb: WriteVerb::PermanentDelete,
            sources: vec![locked_wp],
            destination: None,
            rename_on_collision: false,
            owner_hwnd: 1,
            password: None,
            expected_ids: None,
            targets: Vec::new(),
            check: StepCheck::None,
        };
        let ctrl_w = Arc::clone(&ctrl);
        let h = std::thread::spawn(move || execute_permanent_delete(&req, &ctrl_w));

        let prompt = loop {
            if let Some(p) = ctrl.take_pending_locked_file() {
                break p;
            }
            assert!(!h.is_finished(), "expected locked-file prompt");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(prompt.file_name, "busy.txt");
        assert!(!prompt.error_message.is_empty());

        // Release lock and choose Retry
        lock_guard.take();
        ctrl.resolve_locked_file(LockedFileResolution::Retry);

        let res = h.join().unwrap();
        assert!(!res.aborted);
        assert_eq!(res.outcomes[0].status, ItemStatus::Completed);
        assert!(!locked_file.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn locked_file_skip_all_skips_remaining_locked_files_without_reprompting() {
        let root = std::env::temp_dir().join(format!("lc-xfer-skip-all-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let busy1 = root.join("busy1.txt");
        let busy2 = root.join("busy2.txt");
        let free = root.join("free.txt");
        std::fs::write(&busy1, b"locked1").unwrap();
        std::fs::write(&busy2, b"locked2").unwrap();
        std::fs::write(&free, b"free").unwrap();

        let open_locked = |p: &std::path::Path| {
            let wp = WidePath::from_os_str(p.as_os_str());
            let ext = wp.to_extended_wide_z();
            let h = unsafe {
                CreateFileW(
                    PCWSTR(ext.as_ptr()),
                    FILE_GENERIC_READ.0,
                    FILE_SHARE_READ,
                    None,
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    None,
                )
                .unwrap()
            };
            HandleGuard(h)
        };
        let lock1 = Some(open_locked(&busy1));
        let lock2 = Some(open_locked(&busy2));

        let ctrl = TransferControl::new(WriteVerb::PermanentDelete, String::new(), String::new());
        let req = WriteRequest {
            operation_id: 8,
            verb: WriteVerb::PermanentDelete,
            sources: vec![
                WidePath::from_os_str(busy1.as_os_str()),
                WidePath::from_os_str(busy2.as_os_str()),
                WidePath::from_os_str(free.as_os_str()),
            ],
            destination: None,
            rename_on_collision: false,
            owner_hwnd: 1,
            password: None,
            expected_ids: None,
            targets: Vec::new(),
            check: StepCheck::None,
        };
        let ctrl_w = Arc::clone(&ctrl);
        let h = std::thread::spawn(move || execute_permanent_delete(&req, &ctrl_w));

        let prompt = loop {
            if let Some(p) = ctrl.take_pending_locked_file() {
                break p;
            }
            assert!(!h.is_finished(), "expected locked-file prompt");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(prompt.file_name, "busy1.txt");
        ctrl.resolve_locked_file(LockedFileResolution::SkipAll);

        let res = h.join().unwrap();
        assert!(
            ctrl.take_pending_locked_file().is_none(),
            "SkipAll should prevent subsequent locked-file prompts"
        );
        assert!(!res.aborted);
        assert_eq!(res.outcomes.len(), 3);
        assert_eq!(res.outcomes[0].status, ItemStatus::Skipped);
        assert_eq!(res.outcomes[1].status, ItemStatus::Skipped);
        assert_eq!(res.outcomes[2].status, ItemStatus::Completed);
        assert!(busy1.exists());
        assert!(busy2.exists());
        assert!(!free.exists());

        drop(lock1);
        drop(lock2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn completed_pairs_recorded_for_undo_on_copy_and_move() {
        let root = std::env::temp_dir().join(format!("lc-xfer-undo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        let f1 = src_dir.join("note.txt");
        std::fs::write(&f1, b"hello").unwrap();

        let ctrl_c = TransferControl::new(WriteVerb::Copy, String::new(), String::new());
        let res_c = execute_native_transfer(
            &make_req(
                WriteVerb::Copy,
                vec![WidePath::from_os_str(f1.as_os_str())],
                &dst_dir,
                false,
            ),
            &ctrl_c,
        );
        assert_eq!(res_c.completed_pairs.len(), 1);
        assert_eq!(res_c.completed_pairs[0].1.display_name(), "note.txt");

        let dst2 = root.join("dst2");
        std::fs::create_dir_all(&dst2).unwrap();
        let ctrl_m = TransferControl::new(WriteVerb::Move, String::new(), String::new());
        let res_m = execute_native_transfer(
            &make_req(
                WriteVerb::Move,
                vec![WidePath::from_os_str(f1.as_os_str())],
                &dst2,
                false,
            ),
            &ctrl_m,
        );
        assert_eq!(res_m.completed_pairs.len(), 1);
        assert_eq!(res_m.completed_pairs[0].1.display_name(), "note.txt");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bl053_folder_merge_is_not_recorded_for_undo() {
        let root = std::env::temp_dir().join(format!("lc-bl053-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dst = root.join("dst");
        let mk = |p: &Path, name: &str| {
            std::fs::create_dir_all(p).unwrap();
            std::fs::write(p.join(name), name).unwrap();
            WidePath::from_os_str(p.as_os_str())
        };
        mk(&dst.join("merged"), "already_there.txt");
        let merged = mk(&root.join("a").join("merged"), "new.txt");
        let plain = mk(&root.join("a").join("plain"), "p.txt");
        // The second "twice" merges into the folder the first one just created.
        let twice_a = mk(&root.join("a").join("twice"), "from_a.txt");
        let twice_b = mk(&root.join("b").join("twice"), "from_b.txt");

        let ctrl = TransferControl::new(WriteVerb::Move, String::new(), String::new());
        let res = execute_native_transfer(
            &make_req(
                WriteVerb::Move,
                vec![merged, plain.clone(), twice_a, twice_b],
                &dst,
                false,
            ),
            &ctrl,
        );
        let all_arrived = [
            "merged/already_there.txt",
            "merged/new.txt",
            "plain/p.txt",
            "twice/from_a.txt",
            "twice/from_b.txt",
        ]
        .iter()
        .all(|p| dst.join(p).exists());
        let _ = std::fs::remove_dir_all(&root);

        assert!(all_arrived);
        assert_eq!(res.summary_counts().0, 4, "{:?}", res.outcomes);
        assert_eq!(
            res.completed_pairs,
            [(plain, WidePath::from_os_str(dst.join("plain").as_os_str()))]
        );
    }

    /// Runs one Undo or Redo of a move as the window does.
    fn replay_move(
        stack: &mut crate::model::undo::UndoStack,
        is_undo: bool,
        other_volume: bool,
    ) -> (crate::model::undo::StepReport, WriteResult) {
        use crate::model::undo::{PendingUndoTransition, UndoOp};
        let op = if is_undo {
            stack.pop_undo()
        } else {
            stack.pop_redo()
        }
        .unwrap();
        let UndoOp::Move { items, identities } = op.clone() else {
            panic!("not a move");
        };
        let (old, new): (Vec<_>, Vec<_>) = items.into_iter().unzip();
        let (sources, targets) = if is_undo { (new, old) } else { (old, new) };
        let ctrl = TransferControl::new(WriteVerb::Move, String::new(), String::new());
        ctrl.other_volume.store(other_volume, Ordering::Release);
        let mut req = make_req(WriteVerb::Move, sources, Path::new(""), false);
        req.targets = targets;
        req.expected_ids = Some(identities);
        let res = execute_exact_moves(&req, &ctrl);
        let transition = match is_undo {
            true => PendingUndoTransition::Undo(op),
            false => PendingUndoTransition::Redo(op),
        };
        (stack.settle(transition, &res), res)
    }

    /// Two folders `n` and two files `f.txt` were moved to one place under different names. The
    /// other volume is simulated, so items are copied and deleted.
    #[test]
    fn bl067_items_of_one_name_go_back_to_their_own_folders_and_can_be_redone() {
        use crate::model::undo::{UndoOp, UndoStack};
        for other_volume in [false, true] {
            let root = std::env::temp_dir().join(format!("lc-bl067-same-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            for d in ["x", "y", "D/n", "D/n - Copy"] {
                std::fs::create_dir_all(root.join(d)).unwrap();
            }
            let files = [
                ("x/n/in.txt", "D/n/in.txt"),
                ("y/n/in.txt", "D/n - Copy/in.txt"),
                ("x/f.txt", "D/f.txt"),
                ("y/f.txt", "D/f - Copy.txt"),
            ];
            for (from, to) in files {
                std::fs::write(root.join(to), from).unwrap();
            }
            let pairs = [
                ("x/n", "D/n"),
                ("y/n", "D/n - Copy"),
                ("x/f.txt", "D/f.txt"),
                ("y/f.txt", "D/f - Copy.txt"),
            ];
            let at = |rel: &str| wp(&root.join(rel.replace('/', "\\")));
            let mut stack = UndoStack::new();
            stack.push(UndoOp::Move {
                items: pairs.iter().map(|(a, b)| (at(a), at(b))).collect(),
                identities: pairs
                    .iter()
                    .map(|(_, b)| capture_file_identity(&at(b)))
                    .collect(),
            });
            // Twice, because a copy has a new identity each time.
            for round in 0..2 {
                for is_undo in [true, false] {
                    let (report, res) = replay_move(&mut stack, is_undo, other_volume);
                    let tag = format!("other {other_volume} round {round} undo {is_undo} {res:?}");
                    assert_eq!((report.done, report.problem), (4, None), "{tag}");
                    for (from, to) in files {
                        let (here, gone) = if is_undo { (from, to) } else { (to, from) };
                        assert_eq!(
                            std::fs::read_to_string(root.join(here)).unwrap(),
                            from,
                            "{tag}"
                        );
                        assert!(!root.join(gone).exists(), "{tag}");
                    }
                }
            }
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn bl067_an_exact_move_never_replaces_merges_or_takes_another_item() {
        use crate::model::undo::{UndoOp, UndoStack};
        for other_volume in [false, true] {
            let root = std::env::temp_dir().join(format!("lc-bl067-safe-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            for d in ["x/dir", "D/dir"] {
                std::fs::create_dir_all(root.join(d)).unwrap();
            }
            for f in ["x/taken.txt", "x/dir/old.txt"] {
                std::fs::write(root.join(f), "existing").unwrap();
            }
            for f in [
                "D/taken.txt",
                "D/dir/new.txt",
                "D/swapped.txt",
                "D/unknown.txt",
                "D/lost.txt",
            ] {
                std::fs::write(root.join(f), "moved").unwrap();
            }
            let names = ["taken.txt", "dir", "swapped.txt", "unknown.txt", "lost.txt"];
            let at = |dir: &str, name: &str| wp(&root.join(dir).join(name));
            let mut identities: Vec<_> = names
                .iter()
                .map(|n| capture_file_identity(&at("D", n)))
                .collect();
            identities[3] = None;
            std::fs::rename(root.join("D/swapped.txt"), root.join("D/elsewhere.txt")).unwrap();
            std::fs::write(root.join("D/swapped.txt"), "foreign").unwrap();
            let mut items: Vec<_> = names.iter().map(|n| (at("x", n), at("D", n))).collect();
            items[4].0 = at("no such folder", "lost.txt");
            let mut stack = UndoStack::new();
            stack.push(UndoOp::Move { items, identities });

            let (report, res) = replay_move(&mut stack, true, other_volume);
            let read = |p: &str| std::fs::read_to_string(root.join(p)).unwrap_or_default();
            let kept = [
                read("x/taken.txt") == "existing" && read("D/taken.txt") == "moved",
                read("x/dir/old.txt") == "existing" && read("D/dir/new.txt") == "moved",
                !root.join("x/dir/new.txt").exists(),
                read("D/swapped.txt") == "foreign" && !root.join("x/swapped.txt").exists(),
                read("D/unknown.txt") == "moved" && !root.join("x/unknown.txt").exists(),
                read("D/lost.txt") == "moved" && !root.join("no such folder").exists(),
            ];
            let left_over = std::fs::read_dir(root.join("x")).unwrap().count();
            let _ = std::fs::remove_dir_all(&root);
            assert_eq!(kept, [true; 6], "other {other_volume} {res:?}");
            assert_eq!(left_over, 2, "no staged copy may stay behind");
            assert_eq!(report.done, 0);
            assert!(!res.merged_into_existing);
            // Replaced and unknown items are given up, the others may work later.
            let Some(UndoOp::Move { items, .. }) = stack.pop_undo() else {
                panic!("the step is gone");
            };
            assert_eq!(items.len(), 3);
        }
    }

    /// The name conflict question can stay open for a long time.
    #[test]
    fn bl080_a_chosen_item_that_is_replaced_during_the_question_is_not_moved() {
        let root = std::env::temp_dir().join(format!("lc-bl080-ask-{}", std::process::id()));
        for resolution in [ConflictResolution::Replace, ConflictResolution::KeepBoth] {
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("dest")).unwrap();
            std::fs::write(root.join("a.txt"), "chosen").unwrap();
            std::fs::write(root.join("dest/a.txt"), "existing").unwrap();
            let from = wp(&root.join("a.txt"));
            let ctrl = TransferControl::new(WriteVerb::Move, String::new(), String::new());
            let dest = root.join("dest");
            let mut req = make_req(WriteVerb::Move, vec![from.clone()], &dest, false);
            req.expected_ids = Some(vec![capture_file_identity(&from)]);
            req.owner_hwnd = 1;
            let worker = {
                let ctrl = Arc::clone(&ctrl);
                std::thread::spawn(move || execute_native_transfer(&req, &ctrl))
            };
            while ctrl.take_pending_conflict().is_none() {
                assert!(!worker.is_finished(), "expected a question");
                std::thread::sleep(Duration::from_millis(1));
            }
            std::fs::rename(root.join("a.txt"), root.join("original")).unwrap();
            std::fs::write(root.join("a.txt"), "foreign").unwrap();
            ctrl.resolve_conflict(ConflictDecision {
                resolution,
                apply_all: false,
            });
            let res = worker.join().unwrap();
            let read = |n: &str| std::fs::read_to_string(root.join(n)).unwrap_or_default();
            assert_eq!(res.outcomes[0].status, ITEM_REPLACED, "{resolution:?}");
            assert_eq!(read("a.txt"), "foreign", "{resolution:?}");
            assert_eq!(read("dest/a.txt"), "existing", "{resolution:?}");
            assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 1);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Copies do not check the item in the move path, and neither does a move to another volume.
    #[test]
    fn bl080_an_item_that_is_replaced_during_a_question_is_not_copied_or_merged() {
        let root = std::env::temp_dir().join(format!("lc-bl080-merge-{}", std::process::id()));
        for (verb, resolution, item) in [WriteVerb::Copy, WriteVerb::Move]
            .into_iter()
            .flat_map(|v| {
                [ConflictResolution::Replace, ConflictResolution::KeepBoth].map(|r| (v, r))
            })
            .flat_map(|(v, r)| ["F", "a.txt"].map(|i| (v, r, i)))
        {
            let tag = format!("{verb:?} {resolution:?} {item}");
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("F")).unwrap();
            std::fs::create_dir_all(root.join("dest/F")).unwrap();
            for f in ["F/a.txt", "a.txt", "dest/F/old.txt", "dest/a.txt"] {
                std::fs::write(root.join(f), "original").unwrap();
            }
            let from = wp(&root.join(item));
            let dest = root.join("dest");
            let ctrl = TransferControl::new(verb, String::new(), String::new());
            ctrl.no_native_move.store(true, Ordering::Release);
            let mut req = make_req(verb, vec![from.clone()], &dest, false);
            req.expected_ids = Some(vec![capture_file_identity(&from)]);
            req.owner_hwnd = 1;
            let worker = {
                let ctrl = Arc::clone(&ctrl);
                std::thread::spawn(move || execute_native_transfer(&req, &ctrl))
            };
            while ctrl.take_pending_conflict().is_none() {
                assert!(!worker.is_finished(), "expected a question: {tag}");
                std::thread::sleep(Duration::from_millis(1));
            }
            std::fs::rename(root.join(item), root.join("kept")).unwrap();
            let foreign = if item == "F" { "F/foreign.txt" } else { item };
            std::fs::create_dir_all(root.join("F")).unwrap();
            std::fs::write(root.join(foreign), "foreign").unwrap();
            ctrl.resolve_conflict(ConflictDecision {
                resolution,
                apply_all: false,
            });
            let res = worker.join().unwrap();
            let read = |n: &str| std::fs::read_to_string(root.join(n)).unwrap_or_default();
            assert_eq!(res.outcomes[0].status, ITEM_REPLACED, "{tag}");
            let why = res.error_message.unwrap_or_default();
            assert!(why.contains("was replaced while"), "{tag}: {why}");
            assert_eq!(read(foreign), "foreign", "{tag}");
            assert_eq!(read("dest/a.txt"), "original", "{tag}");
            assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 2, "{tag}");
            assert_eq!(std::fs::read_dir(dest.join("F")).unwrap().count(), 1);
            assert!(!res.merged_into_existing && res.completed_pairs.is_empty());
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Runs a transfer into `dest` with that much free space there, and answers every question
    /// about it. Returns what was asked.
    fn transfer_with_space(
        req: WriteRequest,
        prepare: impl FnOnce(&TransferControl),
        free: u64,
        answers: &[(LockedFileResolution, u64)],
    ) -> (WriteResult, Vec<SpaceShortage>) {
        let ctrl = TransferControl::new(req.verb, String::new(), String::new());
        prepare(&ctrl);
        *ctrl.free_space.lock().unwrap() = Some(free);
        let worker = {
            let ctrl = Arc::clone(&ctrl);
            std::thread::spawn(move || execute_native_transfer(&req, &ctrl))
        };
        let (mut asked, mut answers) = (Vec::new(), answers.iter());
        while !worker.is_finished() {
            if let Some(p) = ctrl.take_pending_locked_file() {
                asked.push(p.shortage.expect("a question about space"));
                let (answer, free) = answers.next().expect("one question too many");
                *ctrl.free_space.lock().unwrap() = Some(*free);
                ctrl.resolve_locked_file(*answer);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        (worker.join().unwrap(), asked)
    }

    #[test]
    fn bl088_a_copy_that_does_not_fit_asks_first() {
        let root = std::env::temp_dir().join(format!("lc-bl088-space-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dest = root.join("dest");
        std::fs::create_dir_all(root.join("F/sub")).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(root.join("F/a.bin"), vec![1u8; 600]).unwrap();
        std::fs::write(root.join("F/sub/b.bin"), vec![1u8; 400]).unwrap();
        let sources = || vec![wp(&root.join("F"))];
        let request = |verb, dest: &std::path::Path| {
            let mut req = make_req(verb, sources(), dest, false);
            req.owner_hwnd = 1;
            req
        };
        let short = |needed, free| SpaceShortage { needed, free };
        let copied = |dest: &std::path::Path| dest.join("F/sub/b.bin").exists();
        use LockedFileResolution::{Cancel, Retry, Skip};

        // Cancel leaves nothing behind.
        let copy = || request(WriteVerb::Copy, &dest);
        let (res, asked) = transfer_with_space(copy(), |_| {}, 999, &[(Cancel, 999)]);
        assert_eq!(asked, [short(1000, 999)]);
        assert!(res.aborted && res.outcomes[0].status == ItemStatus::Cancelled);
        assert!(!dest.join("F").exists());

        // Try again looks again, and the user can go on anyway.
        let answers = [(Retry, 500), (Skip, 500)];
        let (res, asked) = transfer_with_space(copy(), |_| {}, 100, &answers);
        assert_eq!(asked, [short(1000, 100), short(1000, 500)]);
        assert_eq!(res.outcomes[0].status, ItemStatus::Completed);
        assert!(copied(&dest));

        // Enough space, and a check that nobody could answer.
        let other = root.join("other");
        std::fs::create_dir(&other).unwrap();
        let (_, asked) = transfer_with_space(request(WriteVerb::Copy, &other), |_| {}, 1000, &[]);
        assert!(asked.is_empty() && copied(&other));
        std::fs::remove_dir_all(other.join("F")).unwrap();
        let mut req = request(WriteVerb::Copy, &other);
        req.owner_hwnd = 0;
        let (_, asked) = transfer_with_space(req, |_| {}, 0, &[]);
        assert!(asked.is_empty() && copied(&other));

        // A move within a volume needs no space, one to another volume does.
        let moved = root.join("moved");
        std::fs::create_dir(&moved).unwrap();
        let other_volume = |ctrl: &TransferControl| {
            ctrl.no_native_move.store(true, Ordering::Release);
            ctrl.other_volume.store(true, Ordering::Release);
        };
        let to_moved = || request(WriteVerb::Move, &moved);
        let (_, asked) = transfer_with_space(to_moved(), other_volume, 10, &[(Cancel, 10)]);
        assert_eq!(asked, [short(1000, 10)]);
        assert!(copied(&root), "the source is still there");
        let same_volume = |ctrl: &TransferControl| {
            ctrl.no_native_move.store(true, Ordering::Release);
        };
        let (_, asked) = transfer_with_space(to_moved(), same_volume, 0, &[]);
        assert!(asked.is_empty() && copied(&moved) && !copied(&root));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bl088_replaced_files_count_as_space_that_comes_back() {
        let mut need = SpaceNeed::default();
        need.add_file(100, 100);
        need.add_file(50, 200);
        assert_eq!(
            (need.now, need.most),
            (-150, 100),
            "both exist for a moment"
        );
        need.add_file(300, 0);
        assert_eq!((need.now, need.most), (150, 150));
        let mut huge = SpaceNeed::default();
        huge.add_file(u64::MAX, 0);
        huge.add_file(u64::MAX, u64::MAX);
        assert_eq!(huge.most, i64::MAX);

        let root = std::env::temp_dir().join(format!("lc-bl088-replace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (file, size) in [
            ("F/a.bin", 600),
            ("F/b.bin", 500),
            ("F/new/c.bin", 50),
            ("dest/F/a.bin", 600),
            ("dest/F/b.bin", 500),
            ("dest/F/unrelated.bin", 900),
        ] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![1u8; size]).unwrap();
        }
        let ctrl = TransferControl::new(WriteVerb::Copy, String::new(), String::new());
        let mut ctx = TransferCtx::new_without_buffer(&ctrl, HWND::default());
        let mut most = |target: Option<PathBuf>| {
            let mut need = SpaceNeed::default();
            ctx.add_space_need(&mut need, &root.join("F"), target);
            need.most
        };
        assert_eq!(most(None), 1150);
        assert_eq!(
            most(Some(root.join("dest/F"))),
            600,
            "1150 with nothing given back"
        );
        assert_eq!(most(Some(root.join("dest/G"))), 1150);

        assert!(free_space_for(&wp(&root)).is_some_and(|free| free > 0));
        assert_eq!(free_space_for(&wp(&root.join("missing"))), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The question about a file in use can stay open just as long.
    #[test]
    fn bl080_an_item_that_is_replaced_while_a_file_is_in_use_is_not_touched() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = std::env::temp_dir().join(format!("lc-bl080-busy-{}", std::process::id()));
        // In use are the file to copy, a file that is to replace another one, and the source folder
        // once all of it was moved.
        for (verb, item) in [
            (WriteVerb::Copy, "a.txt"),
            (WriteVerb::Move, "b.txt"),
            (WriteVerb::Move, "F"),
        ] {
            let tag = format!("{verb:?} {item}");
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("F")).unwrap();
            std::fs::create_dir_all(root.join("dest")).unwrap();
            for f in ["F/child.txt", "a.txt", "b.txt", "dest/b.txt"] {
                std::fs::write(root.join(f), "original").unwrap();
            }
            let from = wp(&root.join(item));
            let dest = root.join("dest");
            let ctrl = TransferControl::new(verb, String::new(), String::new());
            ctrl.no_native_move.store(item == "F", Ordering::Release);
            let mut req = make_req(verb, vec![from.clone()], &dest, false);
            req.expected_ids = Some(vec![capture_file_identity(&from)]);
            req.owner_hwnd = 1;
            let open = || {
                std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(if item == "F" { 3 } else { 0 })
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
                    .open(root.join(item))
                    .unwrap()
            };
            let mut in_use = (item != "b.txt").then(open);
            let worker = {
                let ctrl = Arc::clone(&ctrl);
                std::thread::spawn(move || execute_native_transfer(&req, &ctrl))
            };
            while ctrl.take_pending_locked_file().is_none() {
                assert!(!worker.is_finished(), "expected a question: {tag}");
                if ctrl.take_pending_conflict().is_some() {
                    in_use = Some(open());
                    ctrl.resolve_conflict(ConflictDecision {
                        resolution: ConflictResolution::Replace,
                        apply_all: false,
                    });
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            drop(in_use);
            std::fs::rename(root.join(item), root.join("kept")).unwrap();
            if item == "F" {
                std::fs::create_dir(root.join("F")).unwrap();
            } else {
                std::fs::write(root.join(item), "foreign").unwrap();
            }
            ctrl.resolve_locked_file(LockedFileResolution::Retry);
            let res = worker.join().unwrap();
            let read = |n: &str| std::fs::read_to_string(root.join(n)).unwrap_or_default();
            assert_eq!(res.outcomes[0].status, ITEM_REPLACED, "{tag}");
            assert!(root.join(item).exists(), "{tag}");
            assert!(item == "F" || read(item) == "foreign", "{tag}");
            assert!(!dest.join("a.txt").exists(), "{tag}");
            assert_eq!(read("dest/b.txt"), "original", "{tag}");
            assert!(res.completed_pairs.is_empty(), "{tag}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Another volume is simulated. A child that is in use cannot be moved, and then the folder is
    /// in both places, whatever the user answers. So is a file whose source cannot be deleted.
    #[test]
    fn bl067_an_item_that_is_in_both_places_is_reported_and_not_tried_again() {
        use crate::model::undo::{PendingUndoTransition, UndoOp, UndoStack};
        use std::os::windows::fs::OpenOptionsExt;
        let root = std::env::temp_dir().join(format!("lc-bl067-split-{}", std::process::id()));
        let answers = [
            Some(LockedFileResolution::Skip),
            Some(LockedFileResolution::Cancel),
            None,
        ];
        for (answer, item) in answers.into_iter().flat_map(|a| [(a, "F"), (a, "one.txt")]) {
            let tag = format!("{item} {answer:?}");
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("x")).unwrap();
            std::fs::create_dir_all(root.join("D/F")).unwrap();
            for f in ["D/F/a.txt", "D/F/b.txt", "D/F/c.txt", "D/one.txt"] {
                std::fs::write(root.join(f), f).unwrap();
            }
            let busy = if item == "F" {
                "D/F/b.txt"
            } else {
                "D/one.txt"
            };
            // Others may read it, but not delete it.
            let held = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(root.join(busy))
                .unwrap();
            let (from, to) = (
                wp(&root.join("D").join(item)),
                wp(&root.join("x").join(item)),
            );
            let identity = capture_file_identity(&from);
            let ctrl = TransferControl::new(WriteVerb::Move, String::new(), String::new());
            ctrl.other_volume.store(true, Ordering::Release);
            let mut req = make_req(WriteVerb::Move, vec![from.clone()], Path::new(""), false);
            req.targets = vec![to.clone()];
            req.expected_ids = Some(vec![identity]);
            req.owner_hwnd = answer.is_some() as isize;
            let worker = {
                let ctrl = Arc::clone(&ctrl);
                std::thread::spawn(move || execute_exact_moves(&req, &ctrl))
            };
            while !worker.is_finished() {
                if ctrl.take_pending_locked_file().is_some() {
                    ctrl.resolve_locked_file(answer.unwrap());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let res = worker.join().unwrap();
            drop(held);
            let in_both = root.join("x").join(item).exists() && root.join("D").join(item).exists();
            assert!(in_both, "{tag}: {res:?}");
            assert_eq!(res.outcomes[0].status, ITEM_IN_BOTH_PLACES, "{tag}");
            let mut stack = UndoStack::new();
            let op = UndoOp::Move {
                items: vec![(to, from)],
                identities: vec![identity],
            };
            let report = stack.settle(PendingUndoTransition::Undo(op), &res);
            let msg = report.problem.expect("the user must be told");
            assert!(msg.contains("in both places"), "{tag}: {msg}");
            assert!(!msg.contains("Nothing was changed"), "{tag}: {msg}");
            assert!(!msg.contains("try again"), "{tag}: {msg}");
            if item == "F" && answer != Some(LockedFileResolution::Cancel) {
                assert!(msg.contains("b.txt"), "{tag}: {msg}");
            }
            assert!(!stack.can_undo() && !stack.can_redo(), "{tag}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The place is taken after the first check, while the item is being copied.
    #[test]
    fn bl067_a_place_taken_during_the_copy_is_not_replaced() {
        let root = std::env::temp_dir().join(format!("lc-bl067-race-{}", std::process::id()));
        for cancel in [false, true] {
            let _ = std::fs::remove_dir_all(&root);
            for d in ["x", "D"] {
                std::fs::create_dir_all(root.join(d)).unwrap();
            }
            let (from, to) = (root.join("D/f - Copy.txt"), root.join("x/f.txt"));
            std::fs::write(&from, "moved").unwrap();
            let ctrl = TransferControl::new(WriteVerb::Move, String::new(), String::new());
            ctrl.other_volume.store(true, Ordering::Release);
            ctrl.pause_before_commit.store(true, Ordering::Release);
            let mut req = make_req(WriteVerb::Move, vec![wp(&from)], Path::new(""), false);
            req.targets = vec![wp(&to)];
            req.expected_ids = Some(vec![capture_file_identity(&wp(&from))]);
            let worker = {
                let ctrl = Arc::clone(&ctrl);
                std::thread::spawn(move || execute_exact_moves(&req, &ctrl))
            };
            while !ctrl.is_paused() && !worker.is_finished() {
                std::thread::sleep(Duration::from_millis(2));
            }
            if cancel {
                ctrl.request_cancel();
            } else {
                std::fs::write(&to, "newer").unwrap();
                ctrl.set_paused(false);
            }
            let res = worker.join().unwrap();
            let state = (
                std::fs::read_to_string(&from).unwrap(),
                std::fs::read_to_string(&to).ok(),
                std::fs::read_dir(root.join("x")).unwrap().count(),
            );
            let _ = std::fs::remove_dir_all(&root);
            if cancel {
                assert_eq!(res.outcomes[0].status, ItemStatus::Cancelled);
                assert_eq!(state, ("moved".to_string(), None, 0));
            } else {
                assert_eq!(res.outcomes[0].status, ItemStatus::Skipped);
                assert_eq!(state, ("moved".to_string(), Some("newer".to_string()), 1));
            }
        }
    }

    /// Every way to merge into a folder that older steps refer to must leave nothing to undo.
    #[test]
    fn bl053_no_older_step_survives_a_merge() {
        use crate::model::undo::{UndoOp, UndoStack};
        let root = std::env::temp_dir().join(format!("lc-bl053-old-{}", std::process::id()));
        for (verb, older) in [
            (WriteVerb::Move, "move"),
            (WriteVerb::Move, "new folder"),
            (WriteVerb::Move, "renamed parent"),
            (WriteVerb::Copy, "move"),
        ] {
            let _ = std::fs::remove_dir_all(&root);
            for d in ["a/X", "b/X", "D"] {
                std::fs::create_dir_all(root.join(d)).unwrap();
            }
            std::fs::write(root.join("b/X/b.txt"), b"b").unwrap();
            let (dest, x) = (root.join("D"), root.join("D").join("X"));
            let mut stack = UndoStack::new();
            let new_folder = |p: &Path| UndoOp::NewFolder {
                path: wp(p),
                identity: capture_file_identity(&wp(p)),
            };
            let merge_into = match older {
                "move" => {
                    let res = transfer(WriteVerb::Move, &root.join("a").join("X"), &dest, false);
                    assert!(!res.merged_into_existing);
                    assert_eq!(res.completed_pairs.len(), 1);
                    stack.push(UndoOp::Move {
                        items: res.completed_pairs,
                        identities: vec![capture_file_identity(&wp(&x))],
                    });
                    dest
                }
                "new folder" => {
                    std::fs::create_dir(&x).unwrap();
                    stack.push(new_folder(&x));
                    dest
                }
                _ => {
                    // D\P is created and renamed to D\Q; the merge goes into D\Q\X.
                    std::fs::create_dir(dest.join("P")).unwrap();
                    stack.push(new_folder(&dest.join("P")));
                    std::fs::rename(dest.join("P"), dest.join("Q")).unwrap();
                    stack.push(UndoOp::Rename {
                        dir: wp(&dest),
                        old_name: "P".into(),
                        new_name: "Q".into(),
                        identity: capture_file_identity(&wp(&dest.join("Q"))),
                    });
                    std::fs::create_dir(dest.join("Q").join("X")).unwrap();
                    dest.join("Q")
                }
            };
            let res = transfer(verb, &root.join("b").join("X"), &merge_into, false);
            let arrived = merge_into.join("X").join("b.txt").exists();
            let _ = std::fs::remove_dir_all(&root);

            assert!(arrived, "{verb:?} {older}");
            assert!(res.completed_pairs.is_empty(), "{verb:?} {older}");
            assert!(res.merged_into_existing, "{verb:?} {older}");
            assert!(stack.clear_after_merge(res.merged_into_existing).is_some());
            assert!(!stack.can_undo() && !stack.can_redo(), "{verb:?} {older}");
        }
    }

    #[test]
    fn bl053_merge_purges_an_earlier_pair_even_if_cancelled_or_differently_cased() {
        for (tag, first, second, cancel) in [
            ("case", "Ärger", "ärger", false),
            ("cancel", "X", "X", true),
        ] {
            let root = std::env::temp_dir().join(format!("lc-bl053-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let (a, b) = (root.join("a").join(first), root.join("b").join(second));
            for d in [&a, &b, &root.join("D")] {
                std::fs::create_dir_all(d).unwrap();
            }
            std::fs::write(a.join("a.txt"), b"a").unwrap();
            std::fs::write(b.join("b.txt"), b"b").unwrap();

            let ctrl = TransferControl::new(WriteVerb::Move, String::new(), String::new());
            ctrl.pause_before_commit.store(cancel, Ordering::Release);
            let req = make_req(
                WriteVerb::Move,
                vec![wp(&a), wp(&b)],
                &root.join("D"),
                false,
            );
            let worker = {
                let ctrl = Arc::clone(&ctrl);
                std::thread::spawn(move || execute_native_transfer(&req, &ctrl))
            };
            if cancel {
                while !ctrl.is_paused() && !worker.is_finished() {
                    std::thread::sleep(Duration::from_millis(2));
                }
                ctrl.request_cancel();
            }
            let res = worker.join().unwrap();
            let b_kept = b.join("b.txt").exists();
            let _ = std::fs::remove_dir_all(&root);

            assert_eq!(res.outcomes[0].status, ItemStatus::Completed, "{tag}");
            assert_eq!(res.aborted, cancel, "{tag}");
            assert_eq!(b_kept, cancel, "{tag}");
            assert!(res.completed_pairs.is_empty(), "{tag}");
            assert!(res.merged_into_existing, "{tag}");
        }
    }

    fn wp(p: &Path) -> WidePath {
        WidePath::from_os_str(p.as_os_str())
    }

    fn junction(link: &Path, target: &Path) {
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(out.status.success(), "mklink /J failed");
    }

    fn fresh_root(tag: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("lc-bl054-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// No owner window, so every conflict is answered with Replace.
    fn transfer(verb: WriteVerb, src: &Path, dest: &Path, rename: bool) -> WriteResult {
        let ctrl = TransferControl::new(verb, String::new(), String::new());
        execute_native_transfer(&make_req(verb, vec![wp(src)], dest, rename), &ctrl)
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn bl051_measured_size_stops_early_is_cancellable_and_ignores_links() {
        let root = std::env::temp_dir().join(format!("lc-bl051-size-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let item = root.join("item");
        std::fs::create_dir_all(item.join("sub")).unwrap();
        std::fs::create_dir_all(root.join("elsewhere")).unwrap();
        std::fs::write(root.join("elsewhere").join("big.bin"), [0u8; 5000]).unwrap();
        std::fs::write(item.join("a.bin"), [0u8; 100]).unwrap();
        std::fs::write(item.join("sub").join("b.bin"), [0u8; 20]).unwrap();
        junction(&item.join("link"), &root.join("elsewhere"));

        std::fs::create_dir_all(item.join("z").join("z2")).unwrap();
        std::fs::write(item.join("z").join("z2").join("c.bin"), [0u8; 3]).unwrap();
        std::fs::write(item.join("z").join("z3.bin"), [0u8; 4]).unwrap();

        let measure =
            |p: &Path, enough: u64, stop: bool| measure_size_no_follow(&wp(p), enough, &|| stop);
        let got = [
            measure(&item, u64::MAX, false),
            measure(&item.join("a.bin"), u64::MAX, false),
            measure(&item.join("link"), u64::MAX, false),
            measure(&root.join("missing"), u64::MAX, false),
            measure(&item, u64::MAX, true),
        ];
        let early = measure(&item, 10, false);
        std::fs::remove_dir(item.join("link")).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(got, [Some(127), Some(100), Some(0), Some(0), None]);
        assert!(early.is_some_and(|n| n > 10));
    }

    #[test]
    fn bl054_transfer_into_the_same_folder_through_a_junction() {
        let root = fresh_root("same");
        let real = root.join("real");
        std::fs::create_dir_all(real.join("sub")).unwrap();
        std::fs::write(real.join("f.txt"), b"data").unwrap();
        std::fs::write(real.join("sub").join("in.txt"), b"inner").unwrap();
        let alias = root.join("alias");
        junction(&alias, &real);

        for item in ["f.txt", "sub"] {
            let res = transfer(WriteVerb::Move, &real.join(item), &alias, false);
            assert!(
                matches!(res.outcomes[0].status, ItemStatus::Failed(_)),
                "{item}: {:?}",
                res.outcomes
            );
            assert!(res.completed_pairs.is_empty());
        }
        assert_eq!(names_in(&real), ["f.txt", "sub"]);

        // Same as copying within one folder: a new name, never a self-replace or self-merge.
        for item in ["f.txt", "sub"] {
            let res = transfer(WriteVerb::Copy, &real.join(item), &alias, false);
            assert_eq!(res.outcomes[0].status, ItemStatus::Completed);
        }
        assert_eq!(
            names_in(&real),
            ["f - Copy.txt", "f.txt", "sub", "sub - Copy"]
        );
        assert_eq!(std::fs::read(real.join("f.txt")).unwrap(), b"data");
        assert_eq!(std::fs::read(real.join("f - Copy.txt")).unwrap(), b"data");
        assert_eq!(names_in(&real.join("sub")), ["in.txt"]);
        std::fs::remove_dir(&alias).unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bl094_duplicated_folder_keeps_the_names_inside_it() {
        let root = fresh_root("dup");
        let real = root.join("real");
        std::fs::create_dir_all(real.join("sub").join("nested")).unwrap();
        std::fs::write(real.join("sub").join("in.txt"), b"in").unwrap();
        std::fs::write(real.join("sub").join("nested").join("n.txt"), b"n").unwrap();
        let alias = root.join("alias");
        junction(&alias, &real);

        let mut got = Vec::new();
        for (dest, rename) in [(&real, true), (&alias, false)] {
            let res = transfer(WriteVerb::Copy, &real.join("sub"), dest, rename);
            let copy = real.join("sub - Copy");
            got.push((
                res.outcomes[0].status,
                names_in(&copy),
                names_in(&copy.join("nested")),
            ));
            std::fs::remove_dir_all(&copy).unwrap();
        }
        std::fs::remove_dir(&alias).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        for (status, top, nested) in got {
            assert_eq!(status, ItemStatus::Completed);
            assert_eq!(top, ["in.txt", "nested"]);
            assert_eq!(nested, ["n.txt"]);
        }
    }

    #[test]
    fn bl054_folder_into_its_own_subtree_through_a_junction() {
        let root = fresh_root("subtree");
        let src = root.join("src");
        std::fs::create_dir_all(src.join("deep").join("er")).unwrap();
        std::fs::write(src.join("f.txt"), b"data").unwrap();
        let to_src = root.join("to_src");
        let to_deep = root.join("to_deep");
        junction(&to_src, &src);
        junction(&to_deep, &src.join("deep"));

        for dest in [&to_src, &to_deep, &to_src.join("deep"), &to_deep.join("er")] {
            for verb in [WriteVerb::Copy, WriteVerb::Move] {
                let res = transfer(verb, &src, dest, false);
                assert!(
                    matches!(res.outcomes[0].status, ItemStatus::Failed(_)),
                    "{verb:?} to {dest:?}: {:?}",
                    res.outcomes
                );
            }
        }
        let kept = names_in(&src) == ["deep", "f.txt"]
            && names_in(&src.join("deep")) == ["er"]
            && names_in(&src.join("deep").join("er")).is_empty();

        // Moving the link itself into the folder it points at is fine: it is not that folder.
        let res = transfer(WriteVerb::Move, &to_deep, &src.join("deep"), false);
        assert_eq!(res.outcomes[0].status, ItemStatus::Completed);
        std::fs::remove_dir(src.join("deep").join("to_deep")).unwrap();
        std::fs::remove_dir(&to_src).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert!(kept);
    }

    /// The copy-then-delete route is what a cross-volume or UNC move uses.
    #[test]
    fn bl054_replace_never_replaces_a_file_or_folder_with_itself() {
        let root = fresh_root("self");
        let real = root.join("real");
        std::fs::create_dir_all(real.join("sub")).unwrap();
        std::fs::write(real.join("f.txt"), b"data").unwrap();
        std::fs::write(real.join("sub").join("in.txt"), b"inner").unwrap();
        let alias = root.join("alias");
        junction(&alias, &real);

        for (item, is_move) in [
            ("f.txt", true),
            ("f.txt", false),
            ("sub", true),
            ("sub", false),
        ] {
            let ctrl = TransferControl::new(WriteVerb::Move, String::new(), String::new());
            let mut ctx = TransferCtx::new(&ctrl, HWND::default(), false);
            let (st, _, _) =
                ctx.copy_entry_recursive(&wp(&real.join(item)), &wp(&alias), true, is_move, false);
            assert!(matches!(st, ItemStatus::Failed(_)), "{item}: {st:?}");
            assert_eq!(names_in(&real), ["f.txt", "sub"]);
            assert_eq!(names_in(&real.join("sub")), ["in.txt"]);
        }
        assert_eq!(std::fs::read(real.join("f.txt")).unwrap(), b"data");
        std::fs::remove_dir(&alias).unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Stands in for a share destination, whose parents above the share root cannot be opened.
    #[test]
    fn bl054_destination_hidden_inside_the_source_is_found_by_the_scan() {
        let root = fresh_root("scan");
        let src = root.join("src");
        let inner = src.join("one").join("two");
        std::fs::create_dir_all(&inner).unwrap();
        let ctrl = TransferControl::new(WriteVerb::Copy, String::new(), String::new());
        let mut ctx = TransferCtx::new(&ctrl, HWND::default(), false);
        let attrs = FILE_ATTRIBUTE_DIRECTORY.0;
        assert_eq!(ctx.scan_entry(&wp(&src), attrs), Ok(()));
        ctx.dest_to_find = ResolvedEntry::open(&wp(&inner));
        assert!(ctx.dest_to_find.is_some());
        assert_eq!(
            ctx.scan_entry(&wp(&src), attrs),
            Err(ScanError::DestinationInside)
        );
        // Even if the scan missed it, the copy does not descend into the destination.
        let (st, _, _) = ctx.copy_entry_recursive(&wp(&src), &wp(&inner), true, false, false);
        assert_eq!(st, INTO_ITSELF);
        assert_eq!(names_in(&inner.join("src").join("one")), [""; 0]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bl054_unreadable_identity_blocks_only_replaces_that_could_lose_the_source() {
        let root = fresh_root("unknown");
        let missing = wp(&root.join("missing"));
        let dir = wp(&root);
        assert_eq!(compare_entries(&missing, &dir), SameEntry::Unknown);
        assert!(TransferCtx::refuse_self_replace(&missing, &dir, true).is_some());
        assert!(TransferCtx::refuse_self_replace(&missing, &dir, false).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bl054_share_folders_are_matched_without_reliable_serials_or_indexes() {
        let entry = |serial, high, low, path: &str| {
            let info = BY_HANDLE_FILE_INFORMATION {
                dwVolumeSerialNumber: serial,
                nFileIndexHigh: high,
                nFileIndexLow: low,
                ..Default::default()
            };
            ResolvedEntry {
                id: usable_identity(&info),
                is_dir: true,
                created: 7,
                links: 1,
                volume: None,
                final_path: Some(WidePath::from_os_str(path.as_ref())),
            }
        };
        let a = entry(1, 0, 9, r"\\srv\one\X");
        let b = entry(2, 0, 9, r"\\srv\two\X");
        assert_eq!(a.same_object(&b), Some(true));
        let newer = ResolvedEntry {
            created: 8,
            ..entry(2, 0, 9, r"\\srv\two\X")
        };
        assert_eq!(a.same_object(&newer), Some(false));
        let undated = || ResolvedEntry {
            created: 0,
            ..entry(1, 0, 9, r"\\srv\one\X")
        };
        let undated_b = ResolvedEntry {
            created: 0,
            ..entry(2, 0, 9, r"\\srv\two\X")
        };
        assert_eq!(undated().same_object(&undated_b), Some(false));
        assert_eq!(a.same_object(&entry(2, 0, 9, r"C:\X")), Some(false));
        let file = |e| ResolvedEntry { is_dir: false, ..e };
        assert_eq!(file(a).same_object(&file(b)), Some(false));

        for index in [0, u32::MAX] {
            let dir = entry(1, index, index, r"\\srv\one\X");
            assert!(dir.id.is_none());
            assert_eq!(dir.same_object(&entry(1, 0, 9, r"\\SRV\one\x")), Some(true));
            assert_eq!(
                dir.same_object(&entry(1, index, index, r"\\srv\two\X")),
                None
            );
            let chain = DestinationChain {
                dir: Some(dir),
                ancestors: Vec::new(),
            };
            assert!(chain.is_incomplete() && !chain.is_identified());
        }
        let unreadable = DestinationChain {
            dir: None,
            ancestors: Vec::new(),
        };
        assert!(unreadable.is_incomplete() && !unreadable.is_identified());
    }

    /// The two names stop being recognizable as one after the check, as with share names that
    /// report different serials.
    #[test]
    fn bl054_move_keeps_a_source_that_is_no_longer_the_copied_file() {
        for replaced_by_commit in [true, false] {
            let root = fresh_root("recheck");
            let (a, d) = (root.join("a"), root.join("d"));
            for dir in [&a, &d] {
                std::fs::create_dir_all(dir).unwrap();
            }
            std::fs::write(a.join("f.txt"), b"data").unwrap();
            std::fs::write(d.join("f.txt"), b"old").unwrap();
            let ctrl = TransferControl::new(WriteVerb::Move, String::new(), String::new());
            ctrl.pause_before_commit.store(true, Ordering::Release);
            let worker = {
                let (ctrl, src, dest) = (Arc::clone(&ctrl), wp(&a.join("f.txt")), wp(&d));
                std::thread::spawn(move || {
                    let mut ctx = TransferCtx::new(&ctrl, HWND::default(), false);
                    ctx.copy_entry_recursive(&src, &dest, true, true, false)
                })
            };
            while !ctrl.is_paused() && !worker.is_finished() {
                std::thread::sleep(Duration::from_millis(2));
            }
            std::fs::rename(&a, root.join("moved")).unwrap();
            if replaced_by_commit {
                junction(&a, &d);
            } else {
                std::fs::create_dir(&a).unwrap();
                std::fs::write(a.join("f.txt"), b"other").unwrap();
            }
            ctrl.set_paused(false);
            let (st, _, detail) = worker.join().unwrap();
            let kept = std::fs::read(a.join("f.txt")).ok();
            let arrived = std::fs::read(d.join("f.txt")).ok();
            if replaced_by_commit {
                std::fs::remove_dir(&a).unwrap();
            }
            let _ = std::fs::remove_dir_all(&root);

            let expected: &[u8] = if replaced_by_commit {
                b"data"
            } else {
                b"other"
            };
            assert_eq!(kept.as_deref(), Some(expected));
            assert_eq!(arrived.as_deref(), Some(&b"data"[..]));
            assert!(matches!(st, ItemStatus::Failed(_)), "{st:?}");
            assert!(detail.is_some_and(|d| d.contains("kept the source")));
        }
    }

    #[test]
    fn bl054_copy_into_an_unidentified_destination_inside_the_source_ends() {
        let root = fresh_root("depth");
        let src = root.join("src");
        let inner = src.join("one").join("two");
        std::fs::create_dir_all(&inner).unwrap();
        let ctrl = TransferControl::new(WriteVerb::Copy, String::new(), String::new());
        let mut ctx = TransferCtx::new(&ctrl, HWND::default(), false);
        assert_eq!(
            ctx.scan_entry(&wp(&src), FILE_ATTRIBUTE_DIRECTORY.0),
            Ok(())
        );
        assert_eq!((ctx.depth, ctx.max_depth), (0, 2));
        ctx.depth_limit = Some(ctx.max_depth);
        let (st, _, _) = ctx.copy_entry_recursive(&wp(&src), &wp(&inner), true, false, false);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(st, INTO_ITSELF);
    }

    #[test]
    fn bl054_hard_links_in_different_folders_are_not_the_same_entry() {
        let root = fresh_root("hard");
        for d in ["a", "b", "c"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let a = root.join("a").join("f.txt");
        let b = root.join("b").join("f.txt");
        let c = root.join("c").join("f.txt");
        std::fs::write(&a, b"data").unwrap();
        std::fs::hard_link(&a, &b).unwrap();
        std::fs::hard_link(&a, &c).unwrap();

        let res = transfer(WriteVerb::Copy, &a, &root.join("b"), false);
        assert_eq!(res.outcomes[0].status, ItemStatus::Completed);
        assert!(
            [&a, &b, &c]
                .iter()
                .all(|p| std::fs::read(p).unwrap() == b"data")
        );

        // a and c are still links to one file; the destination must survive both move routes.
        let res = transfer(WriteVerb::Move, &a, &root.join("c"), false);
        assert_eq!(res.outcomes[0].status, ItemStatus::Completed, "{res:?}");
        assert_eq!(std::fs::read(&c).unwrap(), b"data");
        assert!(!a.exists());

        std::fs::hard_link(&c, &a).unwrap();
        let ctrl = TransferControl::new(WriteVerb::Move, String::new(), String::new());
        let mut ctx = TransferCtx::new(&ctrl, HWND::default(), false);
        let (st, _, _) = ctx.copy_entry_recursive(&wp(&a), &wp(&root.join("c")), true, true, false);
        assert_eq!(st, ItemStatus::Completed);
        assert_eq!(std::fs::read(&c).unwrap(), b"data");
        assert!(!a.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bl054_ordinary_transfers_still_work() {
        let root = fresh_root("ok");
        for d in ["a", "b", "real"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let a = root.join("a").join("f.txt");
        let b = root.join("b").join("f.txt");
        std::fs::write(&a, b"new").unwrap();
        std::fs::write(&b, b"old").unwrap();
        junction(&root.join("alias"), &root.join("real"));

        // Keep both in the same folder.
        let res = transfer(WriteVerb::Copy, &a, &root.join("a"), true);
        assert_eq!(res.outcomes[0].status, ItemStatus::Completed);
        assert_eq!(names_in(&root.join("a")), ["f - Copy.txt", "f.txt"]);
        // Replace a different file of the same name.
        let res = transfer(WriteVerb::Move, &a, &root.join("b"), false);
        assert_eq!(res.outcomes[0].status, ItemStatus::Completed);
        assert_eq!(std::fs::read(&b).unwrap(), b"new");
        // A junction to some other folder is an ordinary destination.
        let res = transfer(WriteVerb::Move, &root.join("b"), &root.join("alias"), false);
        assert_eq!(res.outcomes[0].status, ItemStatus::Completed);
        assert!(root.join("real").join("b").join("f.txt").exists());
        // Case-only rename does not go through here, but shares the identity helper.
        crate::shell::file_ops::rename_item_safe(
            &wp(&root),
            &"a".encode_utf16().collect::<Vec<_>>(),
            "A",
            capture_file_identity(&wp(&root.join("a"))),
        )
        .unwrap();
        assert!(names_in(&root).contains(&"A".to_string()));
        std::fs::remove_dir(root.join("alias")).unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Copies one entry the way a copy, or a move to another volume, does it. Also returns the
    /// copied and expected number of bytes.
    fn copy_entry(
        ctrl: &Arc<TransferControl>,
        src: &Path,
        dest: &Path,
        is_move: bool,
    ) -> (ItemStatus, Option<String>, (u64, u64)) {
        let mut ctx = TransferCtx::new(ctrl, HWND::default(), false);
        let src = wp(src);
        let ext = src.to_extended_wide_z();
        let attrs = unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) };
        ctx.scan_entry(&src, attrs).unwrap();
        let (st, _, detail) = ctx.copy_entry_recursive(&src, &wp(dest), true, is_move, false);
        (st, detail, (ctx.bytes_done, ctx.bytes_total))
    }

    fn new_control(verb: WriteVerb) -> Arc<TransferControl> {
        TransferControl::new(verb, String::new(), String::new())
    }

    fn stream(file: &Path, name: &str) -> std::path::PathBuf {
        format!("{}:{name}", file.display()).into()
    }

    fn attrs_of(p: &Path) -> u32 {
        use std::os::windows::fs::MetadataExt;
        std::fs::symlink_metadata(p).unwrap().file_attributes()
    }

    fn set_attrs(p: &Path, attrs: FILE_FLAGS_AND_ATTRIBUTES) {
        let ext = wp(p).to_extended_wide_z();
        unsafe { SetFileAttributesW(PCWSTR(ext.as_ptr()), attrs) }.unwrap();
    }

    #[test]
    fn bl055_copy_and_move_keep_streams_attributes_and_times() {
        use std::os::windows::fs::MetadataExt;
        let system = FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM;
        for is_move in [false, true] {
            let root = fresh_root("bl055-keep");
            let (dir, dest) = (root.join("dir"), root.join("dest"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::create_dir_all(&dest).unwrap();
            let file = dir.join("setup.exe");
            let big = vec![3u8; 3 << 20];
            std::fs::write(&file, b"content").unwrap();
            std::fs::write(stream(&file, "Zone.Identifier"), b"[ZoneTransfer]").unwrap();
            std::fs::write(stream(&file, "big"), &big).unwrap();
            std::fs::write(dir.join("empty"), b"").unwrap();
            let old = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
            let f = std::fs::File::options().write(true).open(&file).unwrap();
            f.set_modified(old).unwrap();
            let created = f.metadata().unwrap().creation_time();
            drop(f);
            set_attrs(&file, system);
            set_attrs(&dir, system);
            std::thread::sleep(Duration::from_millis(20));

            let verb = if is_move {
                WriteVerb::Move
            } else {
                WriteVerb::Copy
            };
            let (st, detail, bytes) = copy_entry(&new_control(verb), &dir, &dest, is_move);
            let copied = dest.join("dir").join("setup.exe");
            assert_eq!(st, ItemStatus::Completed, "{detail:?}");
            assert_eq!(dir.exists(), !is_move);
            assert_eq!(bytes, (7, 7));
            assert_eq!(std::fs::read(&copied).unwrap(), b"content");
            let zone = std::fs::read(stream(&copied, "Zone.Identifier")).unwrap();
            assert_eq!(zone, b"[ZoneTransfer]");
            assert!(std::fs::read(stream(&copied, "big")).unwrap() == big);
            assert_eq!(attrs_of(&copied) & system.0, system.0);
            assert_eq!(attrs_of(&dest.join("dir")) & system.0, system.0);
            let meta = std::fs::metadata(&copied).unwrap();
            assert_eq!(meta.modified().unwrap(), old);
            assert_eq!(meta.creation_time(), created);
            assert_eq!(names_in(&dest.join("dir")), ["empty", "setup.exe"]);

            for p in [&file, &dir, &copied, &dest.join("dir")] {
                if p.exists() {
                    set_attrs(p, FILE_ATTRIBUTE_NORMAL);
                }
            }
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn bl055_merging_leaves_the_attributes_of_the_existing_folder() {
        let root = fresh_root("bl055-merge");
        let (dir, dest) = (root.join("dir"), root.join("dest"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(dest.join("dir")).unwrap();
        set_attrs(&dir, FILE_ATTRIBUTE_HIDDEN);
        let (st, _, _) = copy_entry(&new_control(WriteVerb::Copy), &dir, &dest, false);
        let hidden = attrs_of(&dest.join("dir")) & FILE_ATTRIBUTE_HIDDEN.0;
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(st, ItemStatus::Completed);
        assert_eq!(hidden, 0);
    }

    #[test]
    fn bl055_cancel_leaves_no_staging_file_even_for_read_only_sources() {
        for during in [true, false] {
            let root = fresh_root("bl055-cancel");
            let (file, dest) = (root.join("file.bin"), root.join("dest"));
            std::fs::create_dir_all(&dest).unwrap();
            std::fs::write(&file, vec![1u8; 20 << 20]).unwrap();
            std::fs::write(stream(&file, "Zone.Identifier"), b"zone").unwrap();
            set_attrs(&file, FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN);

            let ctrl = new_control(WriteVerb::Move);
            if during {
                let c = Arc::clone(&ctrl);
                *ctrl.during_copy.lock().unwrap() = Some(Box::new(move || c.request_cancel()));
            } else {
                ctrl.pause_before_commit.store(true, Ordering::Release);
            }
            let worker = {
                let (ctrl, file, dest) = (Arc::clone(&ctrl), file.clone(), dest.clone());
                std::thread::spawn(move || copy_entry(&ctrl, &file, &dest, true))
            };
            while !during && !ctrl.is_paused() && !worker.is_finished() {
                std::thread::sleep(Duration::from_millis(2));
            }
            if !during {
                assert_eq!(names_in(&dest).len(), 1);
                ctrl.request_cancel();
            }
            let (st, _, _) = worker.join().unwrap();
            let left = names_in(&dest);
            let kept = file.exists();
            set_attrs(&file, FILE_ATTRIBUTE_NORMAL);
            let _ = std::fs::remove_dir_all(&root);
            assert_eq!(st, ItemStatus::Cancelled, "during {during}");
            assert!(left.is_empty(), "during {during}: {left:?}");
            assert!(kept);
        }
    }

    #[test]
    fn bl055_source_that_changes_length_while_copied_is_copied_as_it_ends_up() {
        const MB: usize = 1 << 20;
        for new_len in [5 * MB + 17, 30 * MB] {
            let root = fresh_root("bl055-length");
            let (file, dest) = (root.join("file.bin"), root.join("dest"));
            std::fs::create_dir_all(&dest).unwrap();
            std::fs::write(&file, vec![1u8; 20 * MB]).unwrap();
            let writer = std::fs::File::options().write(true).open(&file).unwrap();
            let ctrl = new_control(WriteVerb::Copy);
            *ctrl.during_copy.lock().unwrap() = Some(Box::new(move || {
                use std::io::{Seek, SeekFrom, Write};
                if new_len < 20 * MB {
                    writer.set_len(new_len as u64).unwrap();
                } else {
                    (&writer).seek(SeekFrom::End(0)).unwrap();
                    (&writer).write_all(&vec![1u8; new_len - 20 * MB]).unwrap();
                }
            }));
            let (st, detail, _) = copy_entry(&ctrl, &file, &dest, false);
            let copied = std::fs::read(dest.join("file.bin")).unwrap();
            let names = names_in(&dest);
            let _ = std::fs::remove_dir_all(&root);
            assert_eq!(st, ItemStatus::Completed, "{detail:?}");
            assert_eq!(copied.len(), new_len);
            assert!(copied.iter().all(|&b| b == 1), "padding was committed");
            assert_eq!(names, ["file.bin"]);
        }
    }

    /// The conflict question can stay open for long, so the source may be another file by then.
    #[test]
    fn bl055_source_replaced_before_copyfile2_opens_it_is_detected() {
        let root = fresh_root("bl055-swap");
        let (file, dest) = (root.join("file.txt"), root.join("dest"));
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(&file, b"checked").unwrap();
        std::fs::write(dest.join("file.txt"), b"existing").unwrap();
        let ctrl = new_control(WriteVerb::Move);
        let worker = {
            let (ctrl, src, dest) = (Arc::clone(&ctrl), wp(&file), wp(&dest));
            std::thread::spawn(move || {
                let mut ctx = TransferCtx::new(&ctrl, HWND(1 as _), false);
                ctx.copy_entry_recursive(&src, &dest, true, true, false)
            })
        };
        while ctrl.take_pending_conflict().is_none() && !worker.is_finished() {
            std::thread::sleep(Duration::from_millis(2));
        }
        std::fs::rename(&file, root.join("old.txt")).unwrap();
        std::fs::write(&file, b"another file").unwrap();
        ctrl.resolve_conflict(ConflictDecision {
            resolution: ConflictResolution::Replace,
            apply_all: false,
        });
        let (st, _, detail) = worker.join().unwrap();
        let kept = std::fs::read(&file).ok();
        let copied = std::fs::read(dest.join("file.txt")).ok();
        let _ = std::fs::remove_dir_all(&root);
        assert!(matches!(st, ItemStatus::Failed(_)), "{st:?}");
        assert!(detail.is_some_and(|d| d.contains("kept the source")));
        assert_eq!(kept.as_deref(), Some(&b"another file"[..]));
        assert_eq!(copied.as_deref(), Some(&b"checked"[..]));
    }

    #[test]
    fn bl055_a_move_keeps_a_source_whose_streams_did_not_arrive() {
        // Without CopyFile2, and with a destination that drops streams although CopyFile2 succeeds.
        for plain in [true, false] {
            for (is_move, stream_name, kept) in [
                (false, "notes", true),
                (true, "", false),
                (true, "notes", true),
                (true, "Zone.Identifier", false),
            ] {
                let root = fresh_root("bl055-streams");
                let (file, dest) = (root.join("file.txt"), root.join("dest"));
                std::fs::create_dir_all(&dest).unwrap();
                std::fs::write(&file, b"content").unwrap();
                if !stream_name.is_empty() {
                    std::fs::write(stream(&file, stream_name), b"zone").unwrap();
                }
                let ctrl = new_control(WriteVerb::Move);
                ctrl.force_plain_copy.store(plain, Ordering::Release);
                ctrl.drop_streams.store(!plain, Ordering::Release);
                let (st, detail, bytes) = copy_entry(&ctrl, &file, &dest, is_move);
                let copied = std::fs::read(dest.join("file.txt")).ok();
                let source_left = file.exists();
                let _ = std::fs::remove_dir_all(&root);

                let tag = format!("plain {plain} move {is_move} '{stream_name}': {detail:?}");
                assert_eq!(copied.as_deref(), Some(&b"content"[..]), "{tag}");
                assert_eq!(bytes, (7, 7), "{tag}");
                assert_eq!(source_left, kept, "{tag}");
                if is_move && kept {
                    assert!(matches!(st, ItemStatus::Failed(_)), "{tag}");
                    assert!(detail.is_some_and(|d| d.contains("kept the source")));
                } else {
                    assert_eq!(st, ItemStatus::Completed, "{tag}");
                }
            }
        }
    }

    #[test]
    fn bl055_many_streams_are_listed() {
        let root = fresh_root("bl055-many");
        let file = root.join("file.txt");
        std::fs::write(&file, b"content").unwrap();
        for n in 0..150 {
            std::fs::write(
                stream(&file, &format!("stream with a long name {n}")),
                b"12",
            )
            .unwrap();
        }
        let f = std::fs::File::open(&file).unwrap();
        use std::os::windows::io::AsRawHandle;
        let streams = important_streams(HANDLE(f.as_raw_handle())).unwrap();
        drop(f);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(streams.len(), 150);
        assert!(streams.iter().all(|(_, size)| *size == 2));
    }

    #[test]
    fn bl055_online_only_cloud_files_are_never_copied_as_sparse() {
        let sparse = FILE_ATTRIBUTE_SPARSE_FILE.0;
        assert!(wants_sparse_copy(sparse | FILE_ATTRIBUTE_ARCHIVE.0));
        assert!(!wants_sparse_copy(FILE_ATTRIBUTE_ARCHIVE.0));
        assert!(!wants_sparse_copy(INVALID_FILE_ATTRIBUTES));
        for not_local in [
            FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_ATTRIBUTE_OFFLINE,
            FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
            FILE_ATTRIBUTE_RECALL_ON_OPEN,
        ] {
            assert!(!wants_sparse_copy(sparse | not_local.0), "{not_local:?}");
        }
    }

    #[test]
    fn bl055_sparse_files_stay_sparse() {
        use windows::Win32::System::IO::DeviceIoControl;
        use windows::Win32::System::Ioctl::FSCTL_SET_SPARSE;
        let root = fresh_root("bl055-sparse");
        let (file, dest) = (root.join("file.bin"), root.join("dest"));
        std::fs::create_dir_all(&dest).unwrap();
        let mut f = std::fs::File::create(&file).unwrap();
        unsafe {
            use std::os::windows::io::AsRawHandle;
            let h = HANDLE(f.as_raw_handle());
            DeviceIoControl(h, FSCTL_SET_SPARSE, None, 0, None, 0, None, None).unwrap();
        }
        std::io::Write::write_all(&mut f, b"start").unwrap();
        f.set_len(32 << 20).unwrap();
        drop(f);
        let ctrl = new_control(WriteVerb::Copy);
        let (st, detail, bytes) = copy_entry(&ctrl, &file, &dest, false);
        let copy = dest.join("file.bin");
        let sparse = attrs_of(&copy) & FILE_ATTRIBUTE_SPARSE_FILE.0;
        let same = std::fs::read(&copy).unwrap() == std::fs::read(&file).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(st, ItemStatus::Completed, "{detail:?}");
        assert_ne!(sparse, 0);
        assert!(same);
        assert_eq!(bytes, (32 << 20, 32 << 20));
    }

    #[test]
    fn bl055_locked_source_can_be_retried_and_open_source_is_copied() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = fresh_root("bl055-locked");
        let (file, dest) = (root.join("file.txt"), root.join("dest"));
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(&file, b"content").unwrap();
        let locked = std::fs::File::options()
            .read(true)
            .share_mode(0)
            .open(&file)
            .unwrap();
        let ctrl = new_control(WriteVerb::Copy);
        let mut req = make_req(WriteVerb::Copy, vec![wp(&file)], &dest, false);
        req.owner_hwnd = 1;
        let worker = {
            let ctrl = Arc::clone(&ctrl);
            std::thread::spawn(move || execute_native_transfer(&req, &ctrl))
        };
        while ctrl.take_pending_locked_file().is_none() {
            assert!(!worker.is_finished(), "expected locked-file prompt");
            std::thread::sleep(Duration::from_millis(2));
        }
        drop(locked);
        // Another program that can write to it does not stop the copy.
        let _writer = std::fs::File::options()
            .write(true)
            .share_mode(7)
            .open(&file)
            .unwrap();
        ctrl.resolve_locked_file(LockedFileResolution::Retry);
        let res = worker.join().unwrap();
        let copied = std::fs::read(dest.join("file.txt")).ok();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(res.outcomes[0].status, ItemStatus::Completed);
        assert_eq!(copied.as_deref(), Some(&b"content"[..]));
    }

    fn file_index(p: &Path) -> Option<FileIdentity> {
        capture_file_identity(&wp(p))
    }

    #[test]
    fn bl064_merge_on_one_volume_renames_what_does_not_exist_yet() {
        let root = fresh_root("bl064-merge");
        let (src, dest) = (root.join("a").join("dir"), root.join("d"));
        let target = dest.join("dir");
        for d in [src.join("new/deep"), src.join("both"), target.join("both")] {
            std::fs::create_dir_all(d).unwrap();
        }
        for (f, text) in [
            ("one.txt", "1"),
            ("same.txt", "from source"),
            ("new/two.txt", "22"),
            ("new/deep/three.txt", "333"),
            ("both/four.txt", "4444"),
        ] {
            std::fs::write(src.join(f), text).unwrap();
        }
        std::fs::write(target.join("same.txt"), "existing").unwrap();
        std::fs::write(target.join("both/old.txt"), "old").unwrap();
        // Moving the link must not touch what it points at.
        let outside = root.join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("keep.txt"), "keep").unwrap();
        junction(&src.join("link"), &outside);
        let moved = ["one.txt", "new", "new/deep/three.txt", "both/four.txt"];
        let ids: Vec<_> = moved.iter().map(|f| file_index(&src.join(f))).collect();

        let ctrl = new_control(WriteVerb::Move);
        let res = execute_native_transfer(
            &make_req(WriteVerb::Move, vec![wp(&src)], &dest, false),
            &ctrl,
        );
        let ids_after: Vec<_> = moved.iter().map(|f| file_index(&target.join(f))).collect();
        let replaced = std::fs::read_to_string(target.join("same.txt")).unwrap();
        let old_kept = target.join("both/old.txt").exists();
        let link_works = target.join("link/keep.txt").exists();
        let link_is_link = attrs_of(&target.join("link")) & FILE_ATTRIBUTE_REPARSE_POINT.0;
        let outside_kept = outside.join("keep.txt").exists();
        let source_left = src.exists();
        let done = ctrl.snapshot();
        std::fs::remove_dir(target.join("link")).unwrap();
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(res.outcomes[0].status, ItemStatus::Completed, "{res:?}");
        assert!(ids.iter().all(Option::is_some));
        assert_eq!(ids, ids_after, "copied instead of renamed");
        assert_eq!(replaced, "from source");
        assert!(old_kept && link_works && outside_kept && !source_left);
        assert_ne!(link_is_link, 0);
        assert_eq!((done.files_done, done.bytes_done), (10, 21));
        assert_eq!(
            (done.files_total, done.bytes_total),
            (done.files_done, done.bytes_done)
        );
        assert!(res.merged_into_existing && res.completed_pairs.is_empty());
    }

    #[test]
    fn bl064_skipped_and_locked_files_stay_in_the_source_folder() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = fresh_root("bl064-skip");
        let (src, dest) = (root.join("a").join("dir"), root.join("d"));
        let target = dest.join("dir");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        for f in ["conflict.txt", "free.txt", "sub/locked.txt", "sub/free.txt"] {
            std::fs::write(src.join(f), "new").unwrap();
        }
        std::fs::write(target.join("conflict.txt"), "existing").unwrap();
        let ctrl = new_control(WriteVerb::Move);
        ctrl.pause_before_commit.store(true, Ordering::Release);
        let mut req = make_req(WriteVerb::Move, vec![wp(&src)], &dest, false);
        req.owner_hwnd = 1;
        let worker = {
            let ctrl = Arc::clone(&ctrl);
            std::thread::spawn(move || execute_native_transfer(&req, &ctrl))
        };
        let mut lock = None;
        let (mut folder_asked, mut file_asked, mut lock_asked) = (0, 0, 0);
        while !worker.is_finished() {
            if let Some(p) = ctrl.take_pending_conflict() {
                let resolution = if p.is_folder_merge {
                    folder_asked += 1;
                    ConflictResolution::Replace
                } else {
                    file_asked += 1;
                    ConflictResolution::Skip
                };
                ctrl.resolve_conflict(ConflictDecision {
                    resolution,
                    apply_all: false,
                });
            }
            if ctrl.take_pending_locked_file().is_some() {
                lock_asked += 1;
                ctrl.resolve_locked_file(LockedFileResolution::Skip);
            }
            if ctrl.is_paused() && lock.is_none() {
                // Keeps the folder from being renamed as a whole, so its files go one by one.
                let options = std::fs::File::options().read(true).share_mode(1).clone();
                lock = Some(options.open(src.join("sub/locked.txt")).unwrap());
                ctrl.set_paused(false);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let res = worker.join().unwrap();
        drop(lock);
        let left = (names_in(&src), names_in(&src.join("sub")));
        let arrived = (names_in(&target), names_in(&target.join("sub")));
        let existing = std::fs::read_to_string(target.join("conflict.txt")).unwrap();
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(res.outcomes[0].status, ItemStatus::Skipped);
        assert_eq!((folder_asked, file_asked, lock_asked), (1, 1, 1));
        assert_eq!(left.0, ["conflict.txt", "sub"]);
        assert_eq!(left.1, ["locked.txt"]);
        assert_eq!(arrived.0, ["conflict.txt", "free.txt", "sub"]);
        assert_eq!(arrived.1, ["free.txt"]);
        assert_eq!(existing, "existing");
    }

    #[test]
    fn bl063_move_keeps_a_source_that_was_written_to_meanwhile() {
        use std::io::Write;
        const LEN: usize = 6 << 20;
        // A longer file during the copy, and the same length with another time before the delete.
        for during_copy in [true, false] {
            let root = fresh_root("bl063-changed");
            let (file, dest) = (root.join("file.bin"), root.join("dest"));
            std::fs::create_dir_all(&dest).unwrap();
            std::fs::write(&file, vec![1u8; LEN]).unwrap();
            let old = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
            let f = std::fs::File::options().write(true).open(&file).unwrap();
            f.set_modified(old).unwrap();
            drop(f);

            let ctrl = new_control(WriteVerb::Move);
            if during_copy {
                let mut writer = std::fs::File::options().append(true).open(&file).unwrap();
                *ctrl.during_copy.lock().unwrap() =
                    Some(Box::new(move || writer.write_all(b"more").unwrap()));
            } else {
                ctrl.pause_before_commit.store(true, Ordering::Release);
            }
            let worker = {
                let (ctrl, file, dest) = (Arc::clone(&ctrl), file.clone(), dest.clone());
                std::thread::spawn(move || copy_entry(&ctrl, &file, &dest, true))
            };
            if !during_copy {
                while !ctrl.is_paused() && !worker.is_finished() {
                    std::thread::sleep(Duration::from_millis(2));
                }
                let mut f = std::fs::File::options().write(true).open(&file).unwrap();
                f.write_all(b"edited").unwrap();
                drop(f);
                ctrl.set_paused(false);
            }
            let (st, detail, _) = worker.join().unwrap();
            let kept = std::fs::read(&file).ok();
            let copied = std::fs::read(dest.join("file.bin")).ok();
            let _ = std::fs::remove_dir_all(&root);

            assert!(matches!(st, ItemStatus::Failed(_)), "{st:?}");
            let detail = detail.unwrap();
            assert!(
                detail.contains("kept the source: it was changed"),
                "{detail}"
            );
            let kept = kept.expect("the edited source was deleted");
            if during_copy {
                assert!(kept.ends_with(b"more"));
            } else {
                assert!(kept.starts_with(b"edited"));
            }
            assert!(copied.is_some_and(|c| c.len() >= LEN));
        }
    }

    #[test]
    fn bl063_only_moves_to_another_volume_flush_their_copies() {
        for (verb, other_volume, plain, fail, flushes) in [
            (WriteVerb::Move, true, false, false, 2),
            (WriteVerb::Move, true, true, false, 2),
            (WriteVerb::Move, true, false, true, 2),
            (WriteVerb::Move, false, false, false, 0),
            (WriteVerb::Copy, true, false, false, 0),
        ] {
            let root = fresh_root("bl063-flush");
            let (src, dest) = (root.join("a").join("dir"), root.join("d"));
            std::fs::create_dir_all(&src).unwrap();
            std::fs::create_dir_all(dest.join("dir")).unwrap();
            for name in ["one.txt", "two.txt"] {
                std::fs::write(src.join(name), "new").unwrap();
                // Existing files make a move on one volume copy as well.
                std::fs::write(dest.join("dir").join(name), "old").unwrap();
            }
            let ctrl = new_control(verb);
            ctrl.other_volume.store(other_volume, Ordering::Release);
            ctrl.force_plain_copy.store(plain, Ordering::Release);
            ctrl.fail_flush.store(fail, Ordering::Release);
            let res = execute_native_transfer(&make_req(verb, vec![wp(&src)], &dest, false), &ctrl);
            let source_left = src.join("one.txt").exists() && src.join("two.txt").exists();
            let copied = std::fs::read_to_string(dest.join("dir").join("two.txt")).unwrap();
            let _ = std::fs::remove_dir_all(&root);

            let tag = format!("{verb:?} other {other_volume} plain {plain} fail {fail}");
            assert_eq!(ctrl.flushes.load(Ordering::Acquire), flushes, "{tag}");
            assert_eq!(copied, "new", "{tag}");
            assert_eq!(source_left, fail || verb == WriteVerb::Copy, "{tag}");
            let completed = res.outcomes[0].status == ItemStatus::Completed;
            assert_eq!(completed, !fail, "{tag}: {res:?}");
        }
    }

    #[test]
    fn bl063_volumes_are_told_apart() {
        let root = fresh_root("bl063-volume");
        let a = ResolvedEntry::open(&wp(&root)).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let with = |serial: u32, guid: Option<&str>| ResolvedEntry {
            id: Some(FileIdentity {
                volume_serial: serial,
                index_high: 1,
                index_low: 1,
            }),
            is_dir: true,
            created: 1,
            links: 1,
            volume: guid.map(|g| g.encode_utf16().collect()),
            final_path: None,
        };
        assert!(a.is_same_volume(&a));
        // Cloned disks share their serial number.
        assert!(!with(7, Some("{a}")).is_same_volume(&with(7, Some("{b}"))));
        assert!(with(7, None).is_same_volume(&with(7, None)));
        assert!(!with(7, None).is_same_volume(&with(8, None)));
        let unknown = ResolvedEntry {
            id: None,
            ..with(7, None)
        };
        assert!(!unknown.is_same_volume(&with(7, None)));
    }

    #[test]
    fn bl063_nothing_saved_right_before_the_delete_is_lost() {
        use std::sync::mpsc;
        let root = fresh_root("bl063-gap");
        let (file, dest) = (root.join("file.txt"), root.join("dest"));
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(&file, b"copied").unwrap();
        let ctrl = new_control(WriteVerb::Move);
        let (tx, rx) = mpsc::channel();
        let (path, moved) = (file.clone(), root.join("moved.txt"));
        *ctrl.before_delete.lock().unwrap() = Some(Box::new(move || {
            // Editing in place is refused; saving by replacing the file works.
            let edit = std::fs::File::options().write(true).open(&path);
            tx.send(edit.err().and_then(|e| e.raw_os_error())).unwrap();
            std::fs::rename(&path, moved).unwrap();
            std::fs::write(&path, b"new version").unwrap();
        }));
        let (st, detail, _) = copy_entry(&ctrl, &file, &dest, true);
        let kept = std::fs::read(&file).ok();
        let old_left = root.join("moved.txt").exists();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(rx.recv().unwrap(), Some(32));
        assert_eq!(kept.as_deref(), Some(&b"new version"[..]));
        assert!(!old_left, "the copied file itself was not deleted");
        assert_eq!(st, ItemStatus::Completed, "{detail:?}");
    }

    #[test]
    fn bl063_source_is_checked_again_after_a_writer_closed_it() {
        use std::os::windows::fs::OpenOptionsExt;
        for edited in [false, true] {
            let root = fresh_root("bl063-writer");
            let (file, dest) = (root.join("file.txt"), root.join("dest"));
            std::fs::create_dir_all(&dest).unwrap();
            std::fs::write(&file, b"copied").unwrap();
            let mut writer = std::fs::File::options()
                .write(true)
                .share_mode(7)
                .open(&file)
                .unwrap();
            set_attrs(&file, FILE_ATTRIBUTE_READONLY);
            let ctrl = new_control(WriteVerb::Move);
            let worker = {
                let (ctrl, src, dest) = (Arc::clone(&ctrl), wp(&file), wp(&dest));
                std::thread::spawn(move || {
                    let mut ctx = TransferCtx::new(&ctrl, HWND(1 as _), false);
                    ctx.copy_entry_recursive(&src, &dest, true, true, false)
                })
            };
            while ctrl.take_pending_locked_file().is_none() {
                assert!(!worker.is_finished(), "expected locked-file prompt");
                std::thread::sleep(Duration::from_millis(2));
            }
            if edited {
                std::io::Write::write_all(&mut writer, b"edited later").unwrap();
            }
            drop(writer);
            ctrl.resolve_locked_file(LockedFileResolution::Retry);
            let (st, _, detail) = worker.join().unwrap();
            let kept = std::fs::read(&file).ok();
            let read_only = kept.is_some() && attrs_of(&file) & FILE_ATTRIBUTE_READONLY.0 != 0;
            for p in [&file, &dest.join("file.txt")] {
                if p.exists() {
                    set_attrs(p, FILE_ATTRIBUTE_NORMAL);
                }
            }
            let _ = std::fs::remove_dir_all(&root);
            if edited {
                assert!(matches!(st, ItemStatus::Failed(_)), "{st:?}");
                assert!(detail.is_some_and(|d| d.contains("it was changed")));
                assert_eq!(kept.as_deref(), Some(&b"edited later"[..]));
                assert!(read_only, "the kept source lost its attribute");
            } else {
                assert_eq!(st, ItemStatus::Completed, "{detail:?}");
                assert_eq!(kept, None);
            }
        }
    }

    #[test]
    fn bl063_read_only_sources_are_deleted_or_stay_read_only() {
        use windows::Win32::Foundation::FreeLibrary;
        use windows::Win32::System::LibraryLoader::{
            LOAD_LIBRARY_AS_IMAGE_RESOURCE, LoadLibraryExW,
        };
        for (old_delete, in_use) in [(false, false), (true, false), (true, true)] {
            let root = fresh_root("bl063-readonly");
            let (file, dest) = (root.join("file.dll"), root.join("dest"));
            std::fs::create_dir_all(&dest).unwrap();
            std::fs::copy(r"C:\Windows\System32\version.dll", &file).unwrap();
            set_attrs(&file, FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN);
            // A mapped program image can be opened for deleting, but not deleted.
            let ext = wp(&file).to_extended_wide_z();
            let image = in_use.then(|| {
                unsafe {
                    LoadLibraryExW(PCWSTR(ext.as_ptr()), None, LOAD_LIBRARY_AS_IMAGE_RESOURCE)
                }
                .unwrap()
            });
            let ctrl = new_control(WriteVerb::Move);
            ctrl.no_modern_delete.store(old_delete, Ordering::Release);
            let (st, detail, _) = copy_entry(&ctrl, &file, &dest, true);
            if let Some(image) = image {
                unsafe { FreeLibrary(image) }.unwrap();
            }
            let left = file.exists();
            let attrs = if left { attrs_of(&file) } else { 0 };
            for p in [&file, &dest.join("file.dll")] {
                if p.exists() {
                    set_attrs(p, FILE_ATTRIBUTE_NORMAL);
                }
            }
            let _ = std::fs::remove_dir_all(&root);

            let tag = format!("old {old_delete} in use {in_use}: {st:?} {detail:?}");
            assert_eq!(left, in_use, "{tag}");
            assert_eq!(st == ItemStatus::Completed, !in_use, "{tag}");
            if in_use {
                let both = FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN;
                assert_eq!(attrs & both.0, both.0, "{tag}");
            }
        }
    }

    #[test]
    fn bl065_failed_and_skipped_files_inside_folders_are_listed() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = fresh_root("bl065-list");
        let (src, dest) = (root.join("a").join("dir"), root.join("d"));
        std::fs::create_dir_all(src.join("sub/deep")).unwrap();
        std::fs::create_dir_all(dest.join("dir/sub/deep")).unwrap();
        for f in ["fine.txt", "sub/deep/locked.txt", "sub/deep/exists.txt"] {
            std::fs::write(src.join(f), "new").unwrap();
        }
        std::fs::write(dest.join("dir/sub/deep/exists.txt"), "old").unwrap();
        let link = src.join("sub").join("link");
        junction(&link, &root.join("d"));

        let ctrl = new_control(WriteVerb::Copy);
        let locked = src.join("sub/deep/locked.txt");
        let lock = std::fs::File::options()
            .read(true)
            .share_mode(0)
            .open(&locked)
            .unwrap();
        let mut req = make_req(WriteVerb::Copy, vec![wp(&src)], &dest, false);
        req.owner_hwnd = 1;
        let worker = {
            let ctrl = Arc::clone(&ctrl);
            std::thread::spawn(move || execute_native_transfer(&req, &ctrl))
        };
        while !worker.is_finished() {
            if let Some(p) = ctrl.take_pending_conflict() {
                let resolution = if p.is_folder_merge {
                    ConflictResolution::Replace
                } else {
                    ConflictResolution::Skip
                };
                ctrl.resolve_conflict(ConflictDecision {
                    resolution,
                    apply_all: false,
                });
            }
            if ctrl.take_pending_locked_file().is_some() {
                ctrl.resolve_locked_file(LockedFileResolution::Skip);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let res = worker.join().unwrap();
        std::fs::remove_dir(&link).unwrap();
        drop(lock);
        let _ = std::fs::remove_dir_all(&root);

        let problems = &res.child_problems;
        let path = |f: &str| src.join(f).to_string_lossy().replace('/', "\\");
        let mut listed: Vec<_> = problems
            .items
            .iter()
            .map(|p| (p.path.clone(), p.status))
            .collect();
        listed.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            listed,
            [
                (path("sub/deep/exists.txt"), ItemStatus::Skipped),
                (path("sub/deep/locked.txt"), ItemStatus::Skipped),
                (path("sub/link"), REFUSED),
            ]
        );
        assert_eq!((problems.failed, problems.skipped), (1, 2));
        assert_eq!(res.outcomes.len(), 1);
    }

    /// Runs `req` and gives these answers to its questions.
    fn run_answering(
        mut req: WriteRequest,
        folder: ConflictResolution,
        file: ConflictResolution,
        locked: LockedFileResolution,
    ) -> WriteResult {
        req.owner_hwnd = 1;
        let ctrl = new_control(req.verb);
        let worker = {
            let ctrl = Arc::clone(&ctrl);
            std::thread::spawn(move || match req.verb {
                WriteVerb::PermanentDelete => execute_permanent_delete(&req, &ctrl),
                _ => execute_native_transfer(&req, &ctrl),
            })
        };
        while !worker.is_finished() {
            if let Some(p) = ctrl.take_pending_conflict() {
                ctrl.resolve_conflict(ConflictDecision {
                    resolution: if p.is_folder_merge { folder } else { file },
                    apply_all: false,
                });
            }
            if ctrl.take_pending_locked_file().is_some() {
                ctrl.resolve_locked_file(locked);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        worker.join().unwrap()
    }

    #[test]
    fn bl116_a_delete_reports_folders_with_files_the_user_skipped() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = fresh_root("bl116-delete");
        // The denied item comes first, so it decides the outcome of its folder.
        for f in ["mixed/a", "deep/a", "deep/b", "denied/a", "unread"] {
            std::fs::create_dir_all(root.join(f)).unwrap();
        }
        let in_use = ["mixed/used.txt", "deep/b/used.txt"].map(|f| root.join(f));
        let locks = in_use.each_ref().map(|f| {
            std::fs::write(f, "keep").unwrap();
            let options = std::fs::File::options().read(true).share_mode(1).clone();
            options.open(f).unwrap()
        });
        std::fs::write(root.join("denied/free.txt"), "x").unwrap();
        let denied = ["mixed/a", "deep/a", "denied/a", "unread"]
            .map(|f| crate::shell::ops_sta::UnreadableItem::new(&root.join(f)));
        let sources = ["mixed", "denied", "deep", "unread"].map(|f| wp(&root.join(f)));
        let results = [LockedFileResolution::Skip, LockedFileResolution::SkipAll].map(|locked| {
            let req = make_req(WriteVerb::PermanentDelete, sources.to_vec(), &root, false);
            let replace = ConflictResolution::Replace;
            run_answering(req, replace, replace, locked)
        });
        let kept = in_use.each_ref().map(|f| f.is_file());
        drop((locks, denied));
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(kept, [true, true]);
        for res in results {
            // Nothing in the outcomes tells them apart.
            assert!(res.outcomes.iter().all(|o| o.status.is_access_denied()));
            assert_eq!(
                res.child_problems.not_for_retry,
                [sources[0].clone(), sources[2].clone()]
            );
        }
    }

    #[test]
    fn bl116_a_transfer_reports_folders_with_items_that_were_skipped_or_kept() {
        use ConflictResolution::{KeepBoth, Replace, Skip};
        let root = fresh_root("bl116-transfer");
        let dest = root.join("d");
        let locked = LockedFileResolution::Skip;
        // Folder answer, file answer, whether there is a conflict, whether it is left out.
        for (i, (verb, folder, file, conflict, left_out)) in [
            (WriteVerb::Copy, Replace, Skip, true, true),
            (WriteVerb::Copy, Replace, KeepBoth, true, true),
            (WriteVerb::Copy, KeepBoth, Replace, true, true),
            (WriteVerb::Copy, Replace, Replace, true, false),
            (WriteVerb::Copy, Replace, Skip, false, false),
            (WriteVerb::Move, Replace, Skip, true, true),
            (WriteVerb::Move, Replace, Replace, true, false),
        ]
        .into_iter()
        .enumerate()
        {
            let name = format!("dir{i}");
            let (src, plain) = (root.join("s").join(&name), root.join("s/plain"));
            std::fs::create_dir_all(src.join("a")).unwrap();
            std::fs::create_dir_all(&plain).unwrap();
            std::fs::write(src.join("z.txt"), "new").unwrap();
            // Merged one by one, because a folder of that name is there too.
            std::fs::create_dir_all(dest.join(&name).join("a")).unwrap();
            if conflict {
                std::fs::write(dest.join(&name).join("z.txt"), "old").unwrap();
            }
            let denied = crate::shell::ops_sta::UnreadableItem::new(&src.join("a"));
            let req = make_req(verb, vec![wp(&plain), wp(&src)], &dest, false);
            let res = run_answering(req, folder, file, locked);
            drop(denied);

            assert!(res.outcomes.iter().any(|o| {
                o.source == wp(&src).to_string_lossy() && o.status.is_access_denied()
            }));
            let want = if left_out { vec![wp(&src)] } else { Vec::new() };
            assert_eq!(res.child_problems.not_for_retry, want, "case {i}");
            std::fs::remove_dir_all(dest.join("plain")).unwrap();
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    fn make_test_recycle_i_v2(orig: &str) -> Vec<u8> {
        let orig_u16: Vec<u16> = orig.encode_utf16().chain(Some(0)).collect();
        let mut v2 = Vec::new();
        v2.extend_from_slice(&2u64.to_le_bytes());
        v2.extend_from_slice(&128u64.to_le_bytes());
        v2.extend_from_slice(&133_500_000_000_000_000u64.to_le_bytes());
        v2.extend_from_slice(&(orig_u16.len() as u32).to_le_bytes());
        for u in &orig_u16 {
            v2.extend_from_slice(&u.to_le_bytes());
        }
        v2
    }

    #[test]
    fn empty_recycle_bin_in_dirs_deletes_paired_nested_and_orphans_preserving_desktop_ini_and_junction_target()
     {
        let root = std::env::temp_dir().join(format!("lc-xfer-empty-rb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let rb1 = root.join("rb1");
        let rb2 = root.join("rb2");
        let sentinel_dir = root.join("sentinel_target");
        std::fs::create_dir_all(&rb1).unwrap();
        std::fs::create_dir_all(&rb2).unwrap();
        std::fs::create_dir_all(&sentinel_dir).unwrap();

        let sentinel_file = sentinel_dir.join("keep.txt");
        std::fs::write(&sentinel_file, b"sentinel-intact").unwrap();
        std::fs::write(rb1.join("desktop.ini"), b"[.ShellClassInfo]\r\n").unwrap();

        // Paired file in rb1
        std::fs::write(
            rb1.join("$IAAA111.txt"),
            make_test_recycle_i_v2(r"C:\Temp\alpha.txt"),
        )
        .unwrap();
        std::fs::write(rb1.join("$RAAA111.txt"), b"alpha").unwrap();

        // Paired nested folder with readonly file + junction to sentinel_dir
        std::fs::write(
            rb1.join("$IBBB222"),
            make_test_recycle_i_v2(r"C:\Temp\Folder"),
        )
        .unwrap();
        let nested_sub = rb1.join("$RBBB222").join("sub");
        std::fs::create_dir_all(&nested_sub).unwrap();
        let ro_file = nested_sub.join("leaf.txt");
        std::fs::write(&ro_file, b"leaf").unwrap();
        let mut perms = std::fs::metadata(&ro_file).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&ro_file, perms).unwrap();

        let junction = rb1.join("$RBBB222").join("junc");
        let mk = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction.to_string_lossy(),
                &sentinel_dir.to_string_lossy(),
            ])
            .output()
            .expect("mklink /J");
        assert!(mk.status.success(), "mklink /J failed");

        // Orphaned $I and orphaned $R in rb1
        std::fs::write(
            rb1.join("$IORPHAN_I.log"),
            make_test_recycle_i_v2(r"C:\Temp\ghost.log"),
        )
        .unwrap();
        std::fs::write(rb1.join("$RORPHAN_R.dat"), b"orphan").unwrap();

        // Paired file in rb2
        std::fs::write(
            rb2.join("$ICCC333.bin"),
            make_test_recycle_i_v2(r"D:\Data\cc.bin"),
        )
        .unwrap();
        std::fs::write(rb2.join("$RCCC333.bin"), b"cc").unwrap();

        let ctrl = TransferControl::new(
            WriteVerb::EmptyRecycleBin,
            "Recycle Bin".to_string(),
            String::new(),
        );
        let req = WriteRequest {
            operation_id: 21,
            verb: WriteVerb::EmptyRecycleBin,
            sources: Vec::new(),
            destination: None,
            rename_on_collision: false,
            owner_hwnd: 0,
            password: None,
            expected_ids: None,
            targets: Vec::new(),
            check: StepCheck::None,
        };
        let rb_dirs = vec![
            WidePath::from_os_str(rb1.as_os_str()),
            WidePath::from_os_str(rb2.as_os_str()),
        ];

        let res = execute_empty_recycle_bin_in_dirs(&req, &ctrl, &rb_dirs, false);
        assert!(!res.aborted, "err: {:?}", res.error_message);
        assert!(res.error_message.is_none());
        assert_eq!(res.summary_counts().0, 5);

        let snap = ctrl.snapshot();
        assert_eq!(snap.phase, TransferPhase::Done);
        assert_eq!(snap.files_total, 5);
        assert_eq!(snap.files_done, 5);

        assert!(rb1.join("desktop.ini").exists());
        assert_eq!(std::fs::read_dir(&rb1).unwrap().count(), 1);
        assert_eq!(std::fs::read_dir(&rb2).unwrap().count(), 0);
        assert_eq!(std::fs::read(&sentinel_file).unwrap(), b"sentinel-intact");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn empty_recycle_bin_in_dirs_cancels_cleanly_and_preserves_unprocessed_items() {
        let root =
            std::env::temp_dir().join(format!("lc-xfer-empty-rb-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let rb = root.join("rb");
        std::fs::create_dir_all(&rb).unwrap();

        for idx in 1..=3 {
            let i_name = format!("$IDDD{idx}.txt");
            let r_name = format!("$RDDD{idx}.txt");
            std::fs::write(
                rb.join(&i_name),
                make_test_recycle_i_v2(&format!("C:\\Temp\\item{idx}.txt")),
            )
            .unwrap();
            std::fs::write(rb.join(&r_name), b"payload").unwrap();
        }
        let rb_dirs = vec![WidePath::from_os_str(rb.as_os_str())];

        // 1. Pre-cancelled
        let ctrl_pre = TransferControl::new(
            WriteVerb::EmptyRecycleBin,
            "Recycle Bin".to_string(),
            String::new(),
        );
        ctrl_pre.request_cancel();
        let req_pre = WriteRequest {
            operation_id: 22,
            verb: WriteVerb::EmptyRecycleBin,
            sources: Vec::new(),
            destination: None,
            rename_on_collision: false,
            owner_hwnd: 0,
            password: None,
            expected_ids: None,
            targets: Vec::new(),
            check: StepCheck::None,
        };
        let res_pre = execute_empty_recycle_bin_in_dirs(&req_pre, &ctrl_pre, &rb_dirs, false);
        assert!(res_pre.aborted);
        assert_eq!(ctrl_pre.snapshot().phase, TransferPhase::Done);
        assert!(rb.join("$IDDD1.txt").exists());
        assert!(rb.join("$RDDD1.txt").exists());

        // 2. Cancelled while paused
        let ctrl_pause = TransferControl::new(
            WriteVerb::EmptyRecycleBin,
            "Recycle Bin".to_string(),
            String::new(),
        );
        assert!(ctrl_pause.toggle_pause());
        let req_pause = WriteRequest {
            operation_id: 23,
            verb: WriteVerb::EmptyRecycleBin,
            sources: Vec::new(),
            destination: None,
            rename_on_collision: false,
            owner_hwnd: 0,
            password: None,
            expected_ids: None,
            targets: Vec::new(),
            check: StepCheck::None,
        };
        let ctrl_w = Arc::clone(&ctrl_pause);
        let rb_dirs_w = rb_dirs.clone();
        let handle = std::thread::spawn(move || {
            execute_empty_recycle_bin_in_dirs(&req_pause, &ctrl_w, &rb_dirs_w, false)
        });
        std::thread::sleep(Duration::from_millis(30));
        ctrl_pause.request_cancel();

        let res_pause = handle.join().unwrap();
        assert!(res_pause.aborted);
        assert_eq!(ctrl_pause.snapshot().phase, TransferPhase::Done);
        for idx in 1..=3 {
            let r_exists = rb.join(format!("$RDDD{idx}.txt")).exists();
            let i_exists = rb.join(format!("$IDDD{idx}.txt")).exists();
            assert_eq!(
                r_exists, i_exists,
                "companion $I and $R must remain paired on cancel for idx {idx}"
            );
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn empty_recycle_bin_in_dirs_handles_empty_dirs_cleanly() {
        let root =
            std::env::temp_dir().join(format!("lc-xfer-empty-rb-zero-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let rb = root.join("rb");
        std::fs::create_dir_all(&rb).unwrap();
        std::fs::write(rb.join("desktop.ini"), b"[.ShellClassInfo]\r\n").unwrap();

        let ctrl = TransferControl::new(
            WriteVerb::EmptyRecycleBin,
            "Recycle Bin".to_string(),
            String::new(),
        );
        let req = WriteRequest {
            operation_id: 24,
            verb: WriteVerb::EmptyRecycleBin,
            sources: Vec::new(),
            destination: None,
            rename_on_collision: false,
            owner_hwnd: 0,
            password: None,
            expected_ids: None,
            targets: Vec::new(),
            check: StepCheck::None,
        };
        let res = execute_empty_recycle_bin_in_dirs(
            &req,
            &ctrl,
            &[WidePath::from_os_str(rb.as_os_str())],
            false,
        );
        assert!(!res.aborted);
        assert!(res.error_message.is_none());
        assert!(res.outcomes.is_empty());
        let snap = ctrl.snapshot();
        assert_eq!(snap.phase, TransferPhase::Done);
        assert_eq!(snap.files_total, 0);
        assert_eq!(snap.files_done, 0);
        assert!(rb.join("desktop.ini").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn empty_recycle_bin_in_dirs_parallel_multi_chunk_across_drives_uses_original_name() {
        let root =
            std::env::temp_dir().join(format!("lc-xfer-empty-rb-multi-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let rb1 = root.join("rb1");
        let rb2 = root.join("rb2");
        std::fs::create_dir_all(&rb1).unwrap();
        std::fs::create_dir_all(&rb2).unwrap();
        std::fs::write(rb1.join("desktop.ini"), b"keep1").unwrap();
        std::fs::write(rb2.join("desktop.ini"), b"keep2").unwrap();

        for idx in 0..100 {
            let suffix = format!("M{idx:04}.txt");
            std::fs::write(
                rb1.join(format!("$I{suffix}")),
                make_test_recycle_i_v2(&format!("C:\\Temp\\orig_a_{idx}.txt")),
            )
            .unwrap();
            std::fs::write(rb1.join(format!("$R{suffix}")), b"a").unwrap();

            std::fs::write(
                rb2.join(format!("$I{suffix}")),
                make_test_recycle_i_v2(&format!("D:\\Temp\\orig_b_{idx}.txt")),
            )
            .unwrap();
            std::fs::write(rb2.join(format!("$R{suffix}")), b"b").unwrap();
        }

        let ctrl = TransferControl::new(
            WriteVerb::EmptyRecycleBin,
            "Recycle Bin".to_string(),
            String::new(),
        );
        let req = WriteRequest {
            operation_id: 25,
            verb: WriteVerb::EmptyRecycleBin,
            sources: Vec::new(),
            destination: None,
            rename_on_collision: false,
            owner_hwnd: 0,
            password: None,
            expected_ids: None,
            targets: Vec::new(),
            check: StepCheck::None,
        };
        let res = execute_empty_recycle_bin_in_dirs(
            &req,
            &ctrl,
            &[
                WidePath::from_os_str(rb1.as_os_str()),
                WidePath::from_os_str(rb2.as_os_str()),
            ],
            false,
        );
        assert!(!res.aborted, "err: {:?}", res.error_message);
        assert!(res.error_message.is_none());
        assert_eq!(res.summary_counts().0, 200);
        let snap = ctrl.snapshot();
        assert_eq!(snap.phase, TransferPhase::Done);
        assert_eq!(snap.files_total, 200);
        assert_eq!(snap.files_done, 200);
        assert!(
            snap.current_item.starts_with("orig_"),
            "expected original filename in current_item, got {:?}",
            snap.current_item
        );
        assert!(rb1.join("desktop.ini").exists());
        assert!(rb2.join("desktop.ini").exists());
        assert_eq!(std::fs::read_dir(&rb1).unwrap().count(), 1);
        assert_eq!(std::fs::read_dir(&rb2).unwrap().count(), 1);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn empty_recycle_bin_in_dirs_skip_locked_preserves_companion_i_file() {
        let root =
            std::env::temp_dir().join(format!("lc-xfer-empty-rb-locked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let rb = root.join("rb");
        std::fs::create_dir_all(&rb).unwrap();

        let locked_i = rb.join("$ILOCK1.txt");
        let locked_r = rb.join("$RLOCK1.txt");
        let free_i = rb.join("$IFREE2.txt");
        let free_r = rb.join("$RFREE2.txt");
        std::fs::write(&locked_i, make_test_recycle_i_v2(r"C:\Temp\locked.txt")).unwrap();
        std::fs::write(&locked_r, b"locked").unwrap();
        std::fs::write(&free_i, make_test_recycle_i_v2(r"C:\Temp\free.txt")).unwrap();
        std::fs::write(&free_r, b"free").unwrap();

        let wp_locked = WidePath::from_os_str(locked_r.as_os_str());
        let ext_locked = wp_locked.to_extended_wide_z();
        let lock_h = unsafe {
            CreateFileW(
                PCWSTR(ext_locked.as_ptr()),
                FILE_GENERIC_READ.0,
                FILE_SHARE_READ, // blocks DeleteFileW with ERROR_SHARING_VIOLATION
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .unwrap()
        };
        let lock_guard = HandleGuard(lock_h);

        let ctrl = TransferControl::new(
            WriteVerb::EmptyRecycleBin,
            "Recycle Bin".to_string(),
            String::new(),
        );
        let req = WriteRequest {
            operation_id: 26,
            verb: WriteVerb::EmptyRecycleBin,
            sources: Vec::new(),
            destination: None,
            rename_on_collision: false,
            owner_hwnd: 1,
            password: None,
            expected_ids: None,
            targets: Vec::new(),
            check: StepCheck::None,
        };
        let ctrl_w = Arc::clone(&ctrl);
        let rb_dirs = vec![WidePath::from_os_str(rb.as_os_str())];
        let h = std::thread::spawn(move || {
            execute_empty_recycle_bin_in_dirs(&req, &ctrl_w, &rb_dirs, false)
        });

        let prompt = loop {
            if let Some(p) = ctrl.take_pending_locked_file() {
                break p;
            }
            assert!(!h.is_finished(), "expected locked-file prompt");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(prompt.file_name, "$RLOCK1.txt");
        ctrl.resolve_locked_file(LockedFileResolution::Skip);

        let res = h.join().unwrap();
        assert!(!res.aborted);
        assert_eq!(res.summary_counts().0, 1); // free pair deleted
        assert_eq!(res.summary_counts().1, 1); // locked pair skipped
        assert!(locked_r.exists());
        assert!(
            locked_i.exists(),
            "companion $I must be preserved when $R is skipped"
        );
        assert!(!free_r.exists());
        assert!(!free_i.exists());

        drop(lock_guard);
        let _ = std::fs::remove_dir_all(&root);
    }
}
