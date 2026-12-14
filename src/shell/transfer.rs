use crate::model::location::WidePath;
use crate::shell::file_ops::{FileIdentity, capture_file_identity};
use crate::shell::ops_sta::{ItemOutcome, ItemStatus, WriteRequest, WriteResult, WriteVerb};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, ERROR_NO_MORE_FILES, FILETIME,
    GetLastError, HANDLE, HWND, LPARAM, WIN32_ERROR, WPARAM,
};
use windows::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateDirectoryW, CreateFileW, DeleteFileW, FILE_ATTRIBUTE_ARCHIVE,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM, FILE_BEGIN,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_SEQUENTIAL_SCAN,
    FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_DELETE,
    FILE_SHARE_NONE, FILE_SHARE_READ, FILE_SHARE_WRITE, FIND_FIRST_EX_LARGE_FETCH, FindClose,
    FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, GetFileAttributesW,
    GetFileSizeEx, GetFileTime, INVALID_FILE_ATTRIBUTES, MOVE_FILE_FLAGS,
    MOVEFILE_REPLACE_EXISTING, MoveFileExW, OPEN_EXISTING, ReadFile, RemoveDirectoryW,
    SetEndOfFile, SetFileAttributesW, SetFilePointerEx, SetFileTime, WIN32_FIND_DATAW, WriteFile,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::PCWSTR;

pub const WM_APP_OPS_CONFLICT: u32 = WM_APP + 3;

const COPY_BUFFER_BYTES: usize = 4 * 1024 * 1024; // 4 MiB sequential buffer
const ERROR_NOT_SAME_DEVICE_CODE: u32 = 17;
const PROGRESS_PUBLISH_INTERVAL: Duration = Duration::from_millis(25);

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
}

#[derive(Default)]
struct ConflictSlot {
    pending: Option<ConflictPrompt>,
    decision: Option<ConflictDecision>,
}

pub struct TransferControl {
    cancel: AtomicBool,
    paused: AtomicBool,
    #[cfg(test)]
    pause_before_commit: AtomicBool,
    pause_mu: Mutex<bool>,
    pause_cv: Condvar,
    conflict_mu: Mutex<ConflictSlot>,
    conflict_cv: Condvar,
    state_mu: Mutex<TransferSnapshot>,
}

impl TransferControl {
    pub fn new(verb: WriteVerb, source_dir: String, dest_dir: String) -> Arc<Self> {
        Arc::new(Self {
            cancel: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            #[cfg(test)]
            pause_before_commit: AtomicBool::new(false),
            pause_mu: Mutex::new(false),
            pause_cv: Condvar::new(),
            conflict_mu: Mutex::new(ConflictSlot::default()),
            conflict_cv: Condvar::new(),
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
        if let Ok(mut s) = self.state_mu.lock() {
            s.is_cancelled = true;
            s.is_paused = false;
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

        let mut g = self.conflict_mu.lock().unwrap();
        g.pending = Some(prompt);
        g.decision = None;
        unsafe {
            let _ = PostMessageW(Some(owner_hwnd), WM_APP_OPS_CONFLICT, WPARAM(0), LPARAM(0));
        }
        while g.decision.is_none() && !self.cancel.load(Ordering::Acquire) {
            g = self.conflict_cv.wait(g).unwrap();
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

static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

fn create_staging_file(dest_dir: &WidePath) -> std::result::Result<(WidePath, HandleGuard), i32> {
    let pid = std::process::id();
    let mut last_err = ERROR_FILE_EXISTS.0 as i32;
    for _ in 0..64 {
        let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let stage_name = format!(".lc-stage-{pid}-{seq}.tmp");
        let stage_u16: Vec<u16> = stage_name.encode_utf16().collect();
        let stage_path = dest_dir.join_child(&stage_u16);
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

fn commit_replace_file(
    src_or_stage_ext: &[u16],
    target: &WidePath,
    target_ext: &[u16],
    expected_dst_id: Option<FileIdentity>,
) -> std::result::Result<(), (ItemStatus, Option<String>)> {
    let tgt_attrs = unsafe { GetFileAttributesW(PCWSTR(target_ext.as_ptr())) };
    if tgt_attrs != INVALID_FILE_ATTRIBUTES && (tgt_attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
        return Err((
            ItemStatus::Failed(5),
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
            MOVEFILE_REPLACE_EXISTING,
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
                MOVE_FILE_FLAGS(0),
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
            | FILE_ATTRIBUTE_ARCHIVE.0;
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
    remembered_conflict: Option<ConflictResolution>,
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
        let now = Instant::now();
        Self {
            control,
            owner_hwnd,
            rename_on_collision,
            remembered_conflict: None,
            buf: vec![0u8; COPY_BUFFER_BYTES],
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

    fn resolve_conflict(&mut self, src: &WidePath, dst: &WidePath) -> ConflictResolution {
        let (src_size, src_ft) = query_file_meta(src);
        self.resolve_conflict_with_meta(src, dst, src_size, src_ft)
    }

    fn resolve_conflict_with_meta(
        &mut self,
        src: &WidePath,
        dst: &WidePath,
        src_size: u64,
        src_ft: u64,
    ) -> ConflictResolution {
        if let Some(res) = self.remembered_conflict {
            return res;
        }
        let (dst_size, dst_ft) = query_file_meta(dst);
        let prompt = ConflictPrompt {
            file_name: src.display_name(),
            dst_path: dst.to_string_lossy(),
            src_size,
            dst_size,
            src_modified_ft: src_ft,
            dst_modified_ft: dst_ft,
        };
        let decision = self.control.ask_conflict(prompt, self.owner_hwnd);
        if decision.apply_all && decision.resolution != ConflictResolution::Cancel {
            self.remembered_conflict = Some(decision.resolution);
        }
        if decision.resolution == ConflictResolution::Cancel {
            self.control.request_cancel();
        }
        decision.resolution
    }

    fn scan_entry(&mut self, path: &WidePath, attrs: u32) -> std::result::Result<(), i32> {
        if self.wait_pause_or_cancel() {
            return Err(0x800704C7u32 as i32);
        }
        let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
        let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;
        if is_dir && !is_reparse {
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
                Err(e) => return Err(e.code().0),
            };
            let _fg = FindGuard(handle);
            loop {
                if self.wait_pause_or_cancel() {
                    return Err(0x800704C7u32 as i32);
                }
                let name = find_entry_name(&find);
                if !is_dot_or_dotdot(&name) {
                    let child = path.join_child(&name);
                    if (find.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0
                        && (find.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) == 0
                    {
                        self.scan_entry(&child, find.dwFileAttributes)?;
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
                        return Err(err.0 as i32);
                    }
                    break;
                }
            }
            Ok(())
        } else {
            let (sz, _) = query_file_meta(path);
            self.files_total += 1;
            self.bytes_total += sz;
            Ok(())
        }
    }

    fn copy_single_file(
        &mut self,
        src: &WidePath,
        dest_dir: &WidePath,
        dest_file_initial: &WidePath,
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
        if (src_attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
            || (src_attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0
        {
            return (
                ItemStatus::Failed(5),
                None,
                Some(format!(
                    "Cannot copy reparse point or directory '{}' as a file.",
                    src.display_name()
                )),
            );
        }

        let src_handle = unsafe {
            CreateFileW(
                PCWSTR(src_ext.as_ptr()),
                FILE_GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_SEQUENTIAL_SCAN,
                None,
            )
        };
        let src_h = match src_handle {
            Ok(h) if !h.is_invalid() => HandleGuard(h),
            Ok(_) => return (ItemStatus::Failed(2), None, None),
            Err(e) => return (ItemStatus::Failed(e.code().0), None, None),
        };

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
        let mut target = if self.rename_on_collision {
            suggest_unique_copy_name(dest_dir, &name, false)
        } else {
            dest_file_initial.clone()
        };
        let mut keep_both_mode = self.rename_on_collision;
        let mut replace_mode = false;
        let mut expected_dst_id: Option<FileIdentity> = None;

        if !self.rename_on_collision && path_exists_any(&target) {
            let tgt_ext = target.to_extended_wide_z();
            let tgt_attrs = unsafe { GetFileAttributesW(PCWSTR(tgt_ext.as_ptr())) };
            let tgt_is_dir = tgt_attrs != INVALID_FILE_ATTRIBUTES
                && (tgt_attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
            let dst_id_at_prompt = if !tgt_is_dir {
                capture_file_identity(&target)
            } else {
                None
            };

            match self.resolve_conflict_with_meta(src, &target, file_size, src_mtime_u64) {
                ConflictResolution::Replace => {
                    if tgt_is_dir {
                        return (
                            ItemStatus::Failed(5),
                            None,
                            Some(format!(
                                "Cannot replace directory '{}' with a file.",
                                target.display_name()
                            )),
                        );
                    }
                    if dst_id_at_prompt.is_none() {
                        return (
                            ItemStatus::Failed(5),
                            None,
                            Some(format!(
                                "Could not capture destination identity for '{}'.",
                                target.display_name()
                            )),
                        );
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

        // Stage bytes into an exclusively created temp file beside the destination.
        let (staging_path, staging_guard) = match create_staging_file(dest_dir) {
            Ok(pair) => pair,
            Err(code) => return (ItemStatus::Failed(code), None, None),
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
                self.publish_progress(TransferPhase::Transferring, &name, 0, file_size, true);

                loop {
                    if self.wait_pause_or_cancel() {
                        aborted_or_err = Some(ItemStatus::Cancelled);
                        break;
                    }
                    let mut n_read = 0u32;
                    let read_res =
                        unsafe { ReadFile(src_h.0, Some(&mut self.buf), Some(&mut n_read), None) };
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
                            &name,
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

            if aborted_or_err.is_none() && has_times {
                let _ = unsafe {
                    SetFileTime(
                        dst_guard.0,
                        Some(&ft_create),
                        Some(&ft_access),
                        Some(&ft_write),
                    )
                };
            }
        }
        drop(src_h);

        if let Some(status) = aborted_or_err {
            unsafe {
                let _ = DeleteFileW(PCWSTR(staging_ext.as_ptr()));
            }
            return (status, None, None);
        }

        #[cfg(test)]
        if self
            .control
            .pause_before_commit
            .swap(false, Ordering::AcqRel)
        {
            self.control.set_paused(true);
        }

        if self.wait_pause_or_cancel() {
            unsafe {
                let _ = DeleteFileW(PCWSTR(staging_ext.as_ptr()));
            }
            return (ItemStatus::Cancelled, None, None);
        }

        let mut final_target = target;
        let mut final_target_ext = final_target.to_extended_wide_z();

        if replace_mode {
            if let Err((st, detail)) = commit_replace_file(
                &staging_ext,
                &final_target,
                &final_target_ext,
                expected_dst_id,
            ) {
                unsafe {
                    let _ = DeleteFileW(PCWSTR(staging_ext.as_ptr()));
                }
                return (st, None, detail);
            }
        } else if keep_both_mode {
            match move_unique_keep_both(&staging_ext, dest_dir, &name, false, Some(final_target)) {
                Ok(committed) => {
                    final_target = committed;
                    final_target_ext = final_target.to_extended_wide_z();
                }
                Err(code) => {
                    unsafe {
                        let _ = DeleteFileW(PCWSTR(staging_ext.as_ptr()));
                    }
                    return (ItemStatus::Failed(code), None, None);
                }
            }
        } else {
            match unsafe {
                MoveFileExW(
                    PCWSTR(staging_ext.as_ptr()),
                    PCWSTR(final_target_ext.as_ptr()),
                    MOVE_FILE_FLAGS(0),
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
                        ) {
                            ConflictResolution::Skip => {
                                unsafe {
                                    let _ = DeleteFileW(PCWSTR(staging_ext.as_ptr()));
                                }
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
                                unsafe {
                                    let _ = DeleteFileW(PCWSTR(staging_ext.as_ptr()));
                                }
                                return (ItemStatus::Cancelled, None, None);
                            }
                            ConflictResolution::KeepBoth => {
                                match move_unique_keep_both(
                                    &staging_ext,
                                    dest_dir,
                                    &name,
                                    false,
                                    None,
                                ) {
                                    Ok(committed) => {
                                        final_target = committed;
                                        final_target_ext = final_target.to_extended_wide_z();
                                    }
                                    Err(code) => {
                                        unsafe {
                                            let _ = DeleteFileW(PCWSTR(staging_ext.as_ptr()));
                                        }
                                        return (ItemStatus::Failed(code), None, None);
                                    }
                                }
                            }
                            ConflictResolution::Replace => {
                                if let Err((st, detail)) = commit_replace_file(
                                    &staging_ext,
                                    &final_target,
                                    &final_target_ext,
                                    dst_id_at_prompt,
                                ) {
                                    unsafe {
                                        let _ = DeleteFileW(PCWSTR(staging_ext.as_ptr()));
                                    }
                                    return (st, None, detail);
                                }
                            }
                        }
                    } else {
                        unsafe {
                            let _ = DeleteFileW(PCWSTR(staging_ext.as_ptr()));
                        }
                        return (ItemStatus::Failed(e.code().0), None, None);
                    }
                }
            }
        }

        apply_preserved_attrs(&final_target_ext, src_attrs);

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
        let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;

        if is_reparse {
            return (
                ItemStatus::Failed(5),
                None,
                Some(format!(
                    "Refused to {} reparse point '{}' without native move.",
                    if move_cleanup { "move" } else { "copy" },
                    src.display_name()
                )),
            );
        }

        let leaf_u16 = src.file_name_u16();
        let default_dst = dest_dir.join_child(leaf_u16);

        if !is_dir {
            let (status, dst_opt, detail) = self.copy_single_file(src, dest_dir, &default_dst);
            if move_cleanup && status == ItemStatus::Completed {
                strip_readonly(src);
                if let Err(e) = unsafe { DeleteFileW(PCWSTR(src_ext.as_ptr())) } {
                    let code = e.code().0;
                    return (
                        ItemStatus::Failed(code),
                        None,
                        Some(format!(
                            "Copied to destination, but could not remove source '{}' (error code {code}).",
                            src.display_name()
                        )),
                    );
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
        let mut created_ok = unsafe { CreateDirectoryW(PCWSTR(target_ext.as_ptr()), None) }.is_ok();
        if !created_ok {
            let code = unsafe { GetLastError() }.0 as i32;
            let tgt_attrs = unsafe { GetFileAttributesW(PCWSTR(target_ext.as_ptr())) };
            let tgt_exists = tgt_attrs != INVALID_FILE_ATTRIBUTES;
            let tgt_is_dir = tgt_exists && (tgt_attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
            let tgt_is_reparse = tgt_exists && (tgt_attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;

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
            if tgt_is_dir && tgt_is_reparse {
                return (
                    ItemStatus::Failed(5),
                    None,
                    Some(format!(
                        "Destination '{}' is a reparse point.",
                        target_dir.display_name()
                    )),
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
                match self.resolve_conflict(src, &target_dir) {
                    ConflictResolution::Replace => {
                        // Merge children with per-file conflict handling without deleting existing dir.
                        created_ok = true;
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
            }

            if !created_ok {
                return (ItemStatus::Failed(code), None, None);
            }
        }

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
                                "Copied to destination, but could not remove source '{}' (error code {code}).",
                                src.display_name()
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
                    let (st, _child_dst, child_detail) = self.copy_entry_recursive(
                        &child_src,
                        &target_dir,
                        false,
                        move_cleanup,
                        false,
                    );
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
                        if first_failure.is_none() {
                            first_failure = Some(ItemStatus::Failed(err.0 as i32));
                        }
                        if first_detail.is_none() {
                            first_detail = Some(format!(
                                "Directory enumeration failed in '{}' (error code {}).",
                                src.display_name(),
                                err.0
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

        self.files_done += 1;
        if let Some(fail) = first_failure {
            return (fail, None, first_detail);
        }
        if !all_children_completed {
            return (ItemStatus::Skipped, None, first_detail);
        }
        if move_cleanup {
            strip_readonly(src);
            if let Err(e) = unsafe { RemoveDirectoryW(PCWSTR(src_ext.as_ptr())) } {
                let code = e.code().0;
                return (
                    ItemStatus::Failed(code),
                    None,
                    Some(format!(
                        "Copied to destination, but could not remove source '{}' (error code {code}).",
                        src.display_name()
                    )),
                );
            }
        }
        (ItemStatus::Completed, Some(target_dir), None)
    }
}

pub fn execute_native_transfer(req: &WriteRequest, control: &Arc<TransferControl>) -> WriteResult {
    let mut affected = Vec::new();
    for s in &req.sources {
        if let Some(p) = s.parent()
            && !affected.contains(&p)
        {
            affected.push(p);
        }
    }
    if let Some(ref d) = req.destination
        && !affected.contains(d)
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
        };
    }

    let owner = HWND(req.owner_hwnd as *mut _);
    let mut ctx = TransferCtx::new(control, owner, req.rename_on_collision);
    let mut outcomes: Vec<ItemOutcome> = Vec::with_capacity(req.sources.len());
    let mut cross_or_copy_sources: Vec<(WidePath, u32, bool)> = Vec::new();
    let mut first_error: Option<String> = None;

    for src in &req.sources {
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

        if req.verb == WriteVerb::Move && !req.rename_on_collision {
            let leaf_u16 = src.file_name_u16();
            let dst_path = dest_dir.join_child(leaf_u16);
            let dst_ext = dst_path.to_extended_wide_z();
            let is_dir = (src_attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
            let is_reparse = (src_attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;

            match unsafe {
                MoveFileExW(
                    PCWSTR(src_ext.as_ptr()),
                    PCWSTR(dst_ext.as_ptr()),
                    MOVE_FILE_FLAGS(0),
                )
            } {
                Ok(()) => {
                    outcomes.push(ItemOutcome {
                        source: src.to_string_lossy(),
                        destination: Some(dst_path.to_string_lossy()),
                        status: ItemStatus::Completed,
                    });
                    continue;
                }
                Err(e) => {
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

                        match ctx.resolve_conflict(src, &dst_path) {
                            ConflictResolution::Replace => {
                                let cur_tgt_attrs =
                                    unsafe { GetFileAttributesW(PCWSTR(dst_ext.as_ptr())) };
                                let cur_tgt_exists = cur_tgt_attrs != INVALID_FILE_ATTRIBUTES;
                                let cur_tgt_is_dir = cur_tgt_exists
                                    && (cur_tgt_attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                                let cur_tgt_is_reparse = cur_tgt_exists
                                    && (cur_tgt_attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;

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
                                        status: ItemStatus::Failed(5),
                                    });
                                    continue;
                                }

                                if !is_dir && !cur_tgt_is_dir {
                                    if is_reparse || cur_tgt_is_reparse {
                                        if first_error.is_none() {
                                            first_error = Some(format!(
                                                "Cannot replace reparse point '{}'.",
                                                dst_path.display_name()
                                            ));
                                        }
                                        outcomes.push(ItemOutcome {
                                            source: src.to_string_lossy(),
                                            destination: None,
                                            status: ItemStatus::Failed(5),
                                        });
                                        continue;
                                    }
                                    match commit_replace_file(
                                        &src_ext,
                                        &dst_path,
                                        &dst_ext,
                                        expected_dst_id,
                                    ) {
                                        Ok(()) => {
                                            outcomes.push(ItemOutcome {
                                                source: src.to_string_lossy(),
                                                destination: Some(dst_path.to_string_lossy()),
                                                status: ItemStatus::Completed,
                                            });
                                        }
                                        Err((st, detail)) => {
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
                                        }
                                    }
                                    continue;
                                }

                                if is_reparse || cur_tgt_is_reparse {
                                    if first_error.is_none() {
                                        first_error = Some(format!(
                                            "Cannot merge reparse point '{}'.",
                                            src.display_name()
                                        ));
                                    }
                                    outcomes.push(ItemOutcome {
                                        source: src.to_string_lossy(),
                                        destination: None,
                                        status: ItemStatus::Failed(5),
                                    });
                                    continue;
                                }

                                // Directory merge/replace falls through to recursive merge-move.
                                cross_or_copy_sources.push((src.clone(), src_attrs, true));
                                continue;
                            }
                            ConflictResolution::KeepBoth => {
                                let name = src.display_name();
                                match move_unique_keep_both(&src_ext, dest_dir, &name, is_dir, None)
                                {
                                    Ok(committed) => {
                                        outcomes.push(ItemOutcome {
                                            source: src.to_string_lossy(),
                                            destination: Some(committed.to_string_lossy()),
                                            status: ItemStatus::Completed,
                                        });
                                    }
                                    Err(code) => {
                                        if first_error.is_none() {
                                            first_error = Some(format!(
                                                "Failed to move '{}' (error code {code}).",
                                                src.display_name()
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
                        cross_or_copy_sources.push((src.clone(), src_attrs, false));
                        continue;
                    }
                    if first_error.is_none() {
                        first_error = Some(e.message());
                    }
                    outcomes.push(ItemOutcome {
                        source: src.to_string_lossy(),
                        destination: None,
                        status: ItemStatus::Failed(e.code().0),
                    });
                }
            }
        } else {
            cross_or_copy_sources.push((src.clone(), src_attrs, false));
        }
    }

    if !cross_or_copy_sources.is_empty() && !control.is_cancelled() {
        for (src, attrs, _) in &cross_or_copy_sources {
            if let Err(code) = ctx.scan_entry(src, *attrs) {
                if control.is_cancelled() {
                    break;
                }
                if first_error.is_none() {
                    first_error = Some(format!(
                        "Failed scanning {} (code {code})",
                        src.display_name()
                    ));
                }
            }
        }
        ctx.publish_progress(TransferPhase::Transferring, "", 0, 0, true);

        let is_move = req.verb == WriteVerb::Move;
        for (src, _, top_level_replace) in &cross_or_copy_sources {
            if control.is_cancelled() {
                outcomes.push(ItemOutcome {
                    source: src.to_string_lossy(),
                    destination: None,
                    status: ItemStatus::Cancelled,
                });
                continue;
            }
            let (st, dst_opt, detail) =
                ctx.copy_entry_recursive(src, dest_dir, true, is_move, *top_level_replace);
            if let Some(d) = detail {
                if first_error.is_none() {
                    first_error = Some(d);
                }
            } else if matches!(st, ItemStatus::Failed(c) if first_error.is_none() && c != 0)
                && let ItemStatus::Failed(code) = st
            {
                first_error = Some(format!(
                    "Failed to {} '{}' (error code {code}).",
                    if is_move { "move" } else { "copy" },
                    src.display_name()
                ));
            }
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
        for (src, _, _) in &cross_or_copy_sources {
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

    WriteResult {
        operation_id: req.operation_id,
        verb: req.verb,
        outcomes,
        aborted,
        affected_locations: affected,
        error_message: first_error,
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
    let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;
    ctx.files_total += 1;
    if is_dir && !is_reparse {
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
                if (find.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0
                    && (find.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) == 0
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
    if ctx.wait_pause_or_cancel() {
        return (ItemStatus::Cancelled, None);
    }
    let ext = path.to_extended_wide_z();
    let attrs = unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        let code = unsafe { GetLastError() }.0.max(2) as i32;
        return (
            ItemStatus::Failed(code),
            Some(format!("Item not found: {}", path.display_name())),
        );
    }
    let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
    let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;

    if is_dir && !is_reparse {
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
                return remove_leaf_no_follow(ctx, path, &ext, attrs, is_dir);
            }
            Err(e) => {
                return (
                    ItemStatus::Failed(e.code().0),
                    Some(format!(
                        "Could not inspect '{}': {}",
                        path.display_name(),
                        e.message()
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
                    let (st, detail) = delete_entry_no_follow(ctx, &child);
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
                                "Could not finish enumerating '{}' (error code {}).",
                                path.display_name(),
                                err.0
                            )),
                        ));
                    }
                    break;
                }
            }
        }
        if let Some(fail) = first_failure {
            ctx.files_done += 1;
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

    remove_leaf_no_follow(ctx, path, &ext, attrs, is_dir)
}

fn remove_leaf_no_follow(
    ctx: &mut TransferCtx<'_>,
    path: &WidePath,
    ext: &[u16],
    attrs: u32,
    is_dir: bool,
) -> (ItemStatus, Option<String>) {
    if ctx.wait_pause_or_cancel() {
        return (ItemStatus::Cancelled, None);
    }
    if (attrs & FILE_ATTRIBUTE_READONLY.0) != 0 {
        let cleared = attrs & !FILE_ATTRIBUTE_READONLY.0;
        let _ =
            unsafe { SetFileAttributesW(PCWSTR(ext.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(cleared)) };
    }
    let res = unsafe {
        if is_dir {
            RemoveDirectoryW(PCWSTR(ext.as_ptr()))
        } else {
            DeleteFileW(PCWSTR(ext.as_ptr()))
        }
    };
    ctx.files_done += 1;
    ctx.publish_progress(
        TransferPhase::Transferring,
        &path.display_name(),
        0,
        0,
        false,
    );
    match res {
        Ok(()) => (ItemStatus::Completed, None),
        Err(e) => (
            ItemStatus::Failed(e.code().0),
            Some(format!(
                "Could not delete '{}': {}",
                path.display_name(),
                e.message()
            )),
        ),
    }
}

pub fn execute_permanent_delete(req: &WriteRequest, control: &Arc<TransferControl>) -> WriteResult {
    let mut affected = Vec::new();
    for s in &req.sources {
        if let Some(p) = s.parent()
            && !affected.contains(&p)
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
        };
    }

    let owner = HWND(req.owner_hwnd as *mut _);
    let mut ctx = TransferCtx::new(control, owner, false);
    let mut first_error: Option<String> = None;

    for src in &req.sources {
        if let Err(code) = count_delete_items(&mut ctx, src) {
            if control.is_cancelled() {
                break;
            }
            if first_error.is_none() {
                first_error = Some(format!(
                    "Failed scanning '{}' (code {code})",
                    src.display_name()
                ));
            }
        }
    }
    ctx.publish_progress(TransferPhase::Transferring, "", 0, 0, true);

    let mut outcomes = Vec::with_capacity(req.sources.len());
    for src in &req.sources {
        if ctx.wait_pause_or_cancel() {
            outcomes.push(ItemOutcome {
                source: src.to_string_lossy(),
                destination: None,
                status: ItemStatus::Cancelled,
            });
            continue;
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
        assert!(matches!(res_rep.outcomes[0].status, ItemStatus::Failed(_)));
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

        let ctrl_fail2 = TransferControl::new(WriteVerb::Move, String::new(), String::new());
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
}
