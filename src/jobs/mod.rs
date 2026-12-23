mod path_probes;

use crate::crash;
use crate::fs::archive::{
    ArchiveError, extract_archive_entries_for_clipboard, extract_archive_entry_for_open,
    extract_archive_entry_for_preview,
};
use crate::fs::archive_temp::ArchiveTemp;
use crate::fs::drives::{
    DriveInfo, KnownFolderSeed, drives_to_raw_batch, enumerate_drives, is_likely_local_fixed,
    probe_drive_details, query_default_pinned_folders, should_probe_media,
};
use crate::fs::eject::eject_drive_root;
use crate::fs::enum_dir::ReadEvent;
use crate::fs::fake_provider::{FakeMode, run_fake_enumeration};
use crate::fs::recycle_bin::enumerate_recycle_bin_streaming;
use crate::fs::search_dir::search_dir_recursive;
use crate::fs::thumbs::{THUMB_EDGE, create_wic_factory, decode_best_thumbnail};
use crate::fs::tree_loader::{TREE_PAGE_SIZE, TreeChildrenResult, enumerate_tree_children};
use crate::fs::watcher::{DirWatcher, WatcherSink};
use crate::metrics::MetricsSink;
use crate::model::entry::{
    DirSnapshot, EntryKey, EntryRecord, FILE_ATTR_DIRECTORY, RawBatch, StorageLimits,
    compute_ext_offset, is_name_surrogate_reparse,
};
use crate::model::filter::{
    CompiledQuery, ProjectionStats, SearchMatchMode, build_projection_query_with_context,
    filter_sorted_indices_query_cancellable,
};
use crate::model::location::{
    Location, WidePath, enumerate_unc_server_shares, eq_ignore_ascii_case_u16,
};
use crate::model::sort::{SortContext, SortSpec};
use crate::model::tab::SearchBackend;
use crate::settings::EverythingMode;
use crate::shell::clipboard::read_clipboard_paths;
use crate::shell::clipboard::{folder_path_in_text, read_clipboard_text};
use crate::shell::columns::{
    ColumnDescriptor, enumerate_os_column_descriptors, read_shell_properties_for_file,
};
use crate::shell::everything_ipc::{
    EverythingIpcClient, EverythingIpcError, EverythingMatchMode, EverythingQuery,
};
use crate::shell::file_ops::read_shortcut_target;
#[cfg(test)]
pub use path_probes::hold_lookups;
pub use path_probes::{PathProbes, ProbeKey, ProbeStep};
use std::collections::{HashMap, VecDeque};
use std::os::windows::io::{AsHandle, AsRawHandle, OwnedHandle};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, PROPERTYKEY, WPARAM};
use windows::Win32::Graphics::Gdi::DeleteObject;
use windows::Win32::Graphics::Imaging::IWICImagingFactory;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAGS_AND_ATTRIBUTES, FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic,
    FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, GetFileAttributesW,
    INVALID_FILE_ATTRIBUTES, WIN32_FIND_DATAW,
};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::IO::CancelSynchronousIo;
use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
use windows::Win32::UI::Shell::{
    FOLDERID_ComputerFolder, FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT, SHFILEINFOW, SHGFI_ICON,
    SHGFI_LARGEICON, SHGFI_PIDL, SHGFI_SMALLICON, SHGFI_SYSICONINDEX, SHGFI_TYPENAME,
    SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SHGetImageList, SHGetKnownFolderIDList,
    SHIL_EXTRALARGE,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON, PostMessageW, WM_APP};
use windows::core::PCWSTR;

pub const WM_APP_WAKE: u32 = WM_APP + 1;

#[derive(Clone, Debug)]
pub struct ProjectionResult {
    pub tab_id: u64,
    pub nav_gen: u64,
    pub view_rev: u64,
    pub ordered_indices: Vec<u32>,
    pub stats: ProjectionStats,
}

#[derive(Debug)]
pub struct IconTypeInfo {
    pub ext_key: String,
    pub type_name: String,
    pub icon: isize, // HICON stored as isize for Send across threads; owned until take_hicon()
    pub dpi: u32,
}

impl IconTypeInfo {
    /// Transfers ownership of the `HICON` to the caller so `Drop` will not destroy it.
    pub fn take_hicon(&mut self) -> HICON {
        let raw = std::mem::replace(&mut self.icon, 0);
        HICON(raw as *mut _)
    }
}

impl Drop for IconTypeInfo {
    fn drop(&mut self) {
        if self.icon != 0 {
            unsafe {
                let _ = DestroyIcon(HICON(self.icon as *mut _));
            }
            self.icon = 0;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddressProbeResult {
    pub tab_id: u64,
    pub probe_gen: u64,
    pub input_path: WidePath,
    pub resolved_dir: WidePath,
    pub reveal_key: Option<EntryKey>,
}

#[derive(Clone, Debug)]
pub struct SearchTask {
    pub tab_id: u64,
    pub nav_gen: u64,
    pub search_gen: u64,
    pub root_dir: WidePath,
    pub query: CompiledQuery,
    pub show_hidden: bool,
    pub show_protected_system: bool,
    pub use_everything: bool,
    pub everything_mode: EverythingMode,
    pub limits: StorageLimits,
}

#[derive(Clone, Debug)]
pub struct SearchResultEntry {
    pub name: Vec<u16>,
    pub rel_dir: Vec<u16>,
    pub attrs: u32,
    pub reparse_tag: u32,
    pub size: u64,
    pub modified_ft: u64,
    pub created_ft: u64,
    pub accessed_ft: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveTempIntent {
    Open,
    Copy,
    QuickLook,
}

#[derive(Clone, Debug)]
pub enum SearchEvent {
    Started {
        tab_id: u64,
        nav_gen: u64,
        search_gen: u64,
        backend: SearchBackend,
    },
    Batch {
        tab_id: u64,
        nav_gen: u64,
        search_gen: u64,
        backend: SearchBackend,
        items: Vec<SearchResultEntry>,
        total_matches: Option<u32>,
        dirs_scanned: Option<u64>,
    },
    End {
        tab_id: u64,
        nav_gen: u64,
        search_gen: u64,
        backend: SearchBackend,
        total_matches: Option<u32>,
        truncated: bool,
        dirs_scanned: Option<u64>,
        access_denied_dirs: u64,
    },
    Error {
        tab_id: u64,
        nav_gen: u64,
        search_gen: u64,
        message: String,
    },
}

#[derive(Debug)]
pub enum JobEvent {
    Read(ReadEvent),
    Projection(ProjectionResult),
    /// The worker panicked on this request, so no result will come.
    ProjectionFailed {
        tab_id: u64,
        nav_gen: u64,
        view_rev: u64,
    },
    Search(SearchEvent),
    KnownFolders(Vec<KnownFolderSeed>),
    DrivesLoaded(Vec<DriveInfo>),
    TreeChildren(TreeChildrenResult),
    IconResolved(IconTypeInfo),
    ThumbnailReady {
        tab_id: u64,
        nav_gen: u64,
        key: String,
        width: u32,
        height: u32,
        pixels: Option<Arc<[u8]>>,
    },
    EjectFinished {
        root: WidePath,
        message: Option<String>,
    },
    WatcherDirty {
        path: WidePath,
    },
    WatcherUnavailable {
        path: WidePath,
    },
    ArchiveTempExtracted {
        tab_id: u64,
        /// The Quick Look request this answers, or 0 for the other intents.
        request: u64,
        archive: WidePath,
        inner_paths: Vec<String>,
        intent: ArchiveTempIntent,
        result: Result<Vec<WidePath>, ArchiveError>,
    },
    FolderRecoveryProbed {
        tab_id: u64,
        nav_gen: u64,
        original_path: WidePath,
        target: Option<Location>,
    },
    /// `folder` is the shortcut's target if that is an existing folder.
    LinkResolved {
        tab_id: u64,
        probe_gen: u64,
        folder: Option<WidePath>,
    },
    /// An existing folder whose path is on the clipboard, and the number of that content.
    ClipboardFolder {
        folder: WidePath,
        number: u32,
    },
    /// Where a reopened tab goes instead of `original`, which could not be read.
    ReopenResolved {
        tab_id: u64,
        probe_gen: u64,
        original: Location,
        resolved: Location,
        notice: Option<String>,
    },
    BreadcrumbChildrenLoaded {
        req_gen: u64,
        parent_dir: WidePath,
        sep_rect: windows::Win32::Foundation::RECT,
        children: Vec<(String, Location)>,
        has_more: bool,
    },
    FolderSizeComputed {
        tab_id: u64,
        nav_gen: u64,
        key: EntryKey,
        bytes: u64,
    },
    FolderSizesDone {
        tab_id: u64,
        nav_gen: u64,
    },
    ColumnsCatalogLoaded(Vec<ColumnDescriptor>),
    ShellPropsReady {
        tab_id: u64,
        nav_gen: u64,
        items: Vec<(String, Vec<(String, String)>)>,
    },
}

#[derive(Clone)]
struct ReadTask {
    tab_id: u64,
    nav_gen: u64,
    location: Location,
    cancel: Arc<AtomicBool>,
    fake_mode: Option<FakeMode>,
}

/// Which reader threads serve a read. A read that can stall for long must not share a lane with
/// reads that should always be quick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadLane {
    /// Folders on fixed drives.
    Local,
    /// This PC, the Recycle Bin and archives on fixed drives: can take seconds, and a drive that
    /// does not answer can hold up This PC.
    Virtual,
    /// Network, removable and test paths, including archives stored there.
    Remote,
}

impl ReadLane {
    /// Whether a cancelled read that is blocked in I/O is aborted. Only where a read can hang for
    /// long: a volume query on a fixed drive never came back once it was aborted, and then not
    /// even the process could be ended. Other reads stop at their cancel flag between two calls.
    fn aborts_blocked_reads(self) -> bool {
        self == ReadLane::Remote
    }
}

fn read_lane(location: &Location, fake_mode: Option<&FakeMode>) -> ReadLane {
    if fake_mode.is_some() {
        return ReadLane::Remote;
    }
    match location {
        Location::ThisPc | Location::RecycleBin => ReadLane::Virtual,
        Location::Archive { archive, .. } if is_likely_local_fixed(archive) => ReadLane::Virtual,
        Location::FsPath(path) if is_likely_local_fixed(path) => ReadLane::Local,
        Location::Archive { .. } | Location::FsPath(_) => ReadLane::Remote,
    }
}

/// How often a cancelled read that is still running is aborted again. One attempt is not enough:
/// it does nothing if the reader is between two I/O calls at that moment.
const READ_ABORT_RETRY: Duration = Duration::from_millis(50);
const SHUTDOWN_WAIT: Duration = Duration::from_millis(800);

/// The read a reader thread is running now, identified by that read's own cancel flag.
#[derive(Default)]
struct CurrentRead(Mutex<Option<Arc<AtomicBool>>>);

impl CurrentRead {
    fn begin(&self, cancel: &Arc<AtomicBool>) -> CurrentReadGuard<'_> {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(cancel));
        CurrentReadGuard(self)
    }
}

struct CurrentReadGuard<'a>(&'a CurrentRead);

/// Let `lc-read-abort` abort a preview's reads, if they can hang like those of the remote lane.
fn begin_archive_read<'a>(
    current: &'a CurrentRead,
    archive: &WidePath,
    cancel: &Arc<AtomicBool>,
) -> Option<CurrentReadGuard<'a>> {
    (!is_likely_local_fixed(archive)).then(|| current.begin(cancel))
}

impl Drop for CurrentReadGuard<'_> {
    fn drop(&mut self) {
        *self.0.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

struct ReaderThread {
    #[cfg(test)]
    name: &'static str,
    thread: OwnedHandle,
    current: Arc<CurrentRead>,
}

impl ReaderThread {
    /// Abort the I/O of the current read if it was cancelled. Returns true while such a read is
    /// still running. The lock is held across the call, so the thread cannot move on to another
    /// read between the check and the abort.
    fn abort_cancelled_read(&self, shutdown: bool) -> bool {
        let current = self.current.0.lock().unwrap_or_else(|e| e.into_inner());
        let cancelled = current
            .as_ref()
            .is_some_and(|cancel| shutdown || cancel.load(Ordering::Acquire));
        if cancelled {
            unsafe {
                let _ = CancelSynchronousIo(HANDLE(self.thread.as_raw_handle()));
            }
        }
        cancelled
    }
}

/// Wakes the `lc-read-abort` thread after a read was cancelled.
#[derive(Default)]
struct ReadAbortSignal {
    pending: Mutex<bool>,
    cv: Condvar,
}

impl ReadAbortSignal {
    fn notify(&self) {
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.cv.notify_one();
    }

    /// Wait for the next notification, or at most `READ_ABORT_RETRY` when `retry` is set.
    fn wait(&self, retry: bool) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if retry && !*pending {
            pending = self
                .cv
                .wait_timeout(pending, READ_ABORT_RETRY)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        while !retry && !*pending {
            pending = self.cv.wait(pending).unwrap_or_else(|e| e.into_inner());
        }
        *pending = false;
    }
}

/// Free readers stuck in I/O for a read nobody wants any more. Runs on its own thread because
/// aborting calls into the file system driver, which must not happen on the UI thread.
fn run_read_aborter(readers: &[ReaderThread], signal: &ReadAbortSignal, shutdown: &AtomicBool) {
    let mut still_running = false;
    let mut stop_at = None;
    loop {
        signal.wait(still_running);
        let stopping = shutdown.load(Ordering::Acquire);
        still_running = false;
        for reader in readers {
            still_running |= reader.abort_cancelled_read(stopping);
        }
        if stopping {
            let stop_at = *stop_at.get_or_insert_with(|| Instant::now() + SHUTDOWN_WAIT);
            if !still_running || Instant::now() >= stop_at {
                return;
            }
        }
    }
}

#[derive(Clone)]
struct ProjectionTask {
    tab_id: u64,
    nav_gen: u64,
    view_rev: u64,
    snapshot: Arc<DirSnapshot>,
    query: CompiledQuery,
    show_hidden: bool,
    show_protected_system: bool,
    sort: SortSpec,
    folder_sizes: Option<Arc<HashMap<EntryKey, u64>>>,
    type_names: Option<Arc<HashMap<String, String>>>,
    cached_base_sorted: Option<(Arc<Vec<u32>>, ProjectionStats)>,
    cancel: Arc<AtomicBool>,
}

/// Returns `None` if the request was cancelled.
fn run_projection(t: &ProjectionTask) -> Option<(Vec<u32>, ProjectionStats)> {
    #[cfg(test)]
    panic_if_test_tab(t.tab_id);
    if let Some((base_idx, base_stats)) = &t.cached_base_sorted {
        let filtered =
            filter_sorted_indices_query_cancellable(&t.snapshot, base_idx, &t.query, &t.cancel)?;
        let mut stats = base_stats.clone();
        stats.matched_count = filtered.len();
        return Some((filtered, stats));
    }
    build_projection_query_with_context(
        &t.snapshot,
        &t.query,
        t.show_hidden,
        t.show_protected_system,
        t.sort,
        SortContext {
            folder_sizes: t.folder_sizes.as_deref(),
            type_names: t.type_names.as_deref(),
        },
        &t.cancel,
    )
}

/// Requests of this tab panic, to test that the workers survive.
#[cfg(test)]
const PANIC_TAB: u64 = u64::MAX - 78;

#[cfg(test)]
fn panic_if_test_tab(tab_id: u64) {
    assert!(tab_id != PANIC_TAB, "test panic in a worker task");
}

struct QueuedSearchTask {
    task: SearchTask,
    cancel: Arc<AtomicBool>,
}

struct LatestSlot<T> {
    state: Mutex<Option<T>>,
    cv: Condvar,
}

impl<T> LatestSlot<T> {
    fn new() -> Self {
        Self {
            state: Mutex::new(None),
            cv: Condvar::new(),
        }
    }
    fn replace(&self, item: T) {
        if let Ok(mut g) = self.state.lock() {
            *g = Some(item);
            self.cv.notify_one();
        }
    }
    fn clear(&self) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    fn wake_all(&self) {
        // With the lock held, no worker can be between its check for shutdown and its wait.
        let _state = self.state.lock();
        self.cv.notify_all();
    }
}

struct PreviewTask {
    request: u64,
    tab_id: u64,
    archive: WidePath,
    inner_path: String,
    password: Option<String>,
    cancel: Arc<AtomicBool>,
}

/// The newest Quick Look request for an item in an archive.
struct PreviewRequest {
    request: u64,
    tab_id: u64,
    archive: WidePath,
    inner_path: String,
    password: Option<String>,
    cancel: Arc<AtomicBool>,
    answered: bool,
}

#[derive(Default)]
struct PreviewRequests {
    last: u64,
    current: Option<PreviewRequest>,
}

/// Leftovers of processes that have ended can wait until the start is over.
const TEMP_SWEEP_DELAY: Duration = Duration::from_secs(30);

struct PreviewWorker {
    slot: Arc<LatestSlot<PreviewTask>>,
    temp: Arc<ArchiveTemp>,
    current: Arc<CurrentRead>,
    tx: SyncSender<JobEvent>,
    ui_hwnd: Arc<AtomicU64>,
    wake_pending: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
}

impl PreviewWorker {
    fn run(&self) {
        let mut sweep_at = Some(Instant::now() + TEMP_SWEEP_DELAY);
        while let Some(task) = self.next_task(&mut sweep_at) {
            self.read_item(&task);
        }
        let _ = crash::catch(|| self.temp.close());
    }

    /// Waits for a request, and starts the clean-up once. Returns `None` on shutdown.
    fn next_task(&self, sweep_at: &mut Option<Instant>) -> Option<PreviewTask> {
        let mut state = self.slot.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if self.shutdown.load(Ordering::Acquire) {
                return None;
            }
            if let Some(task) = state.take() {
                return Some(task);
            }
            let wait = sweep_at.map(|at| at.saturating_duration_since(Instant::now()));
            state = match wait {
                None => self.slot.cv.wait(state).unwrap_or_else(|e| e.into_inner()),
                Some(wait) if !wait.is_zero() => {
                    self.slot
                        .cv
                        .wait_timeout(state, wait)
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
                Some(_) => {
                    *sweep_at = None;
                    self.spawn_temp_sweep();
                    state
                }
            };
        }
    }

    /// On a thread of its own, because reading the clipboard waits for the program that filled it.
    /// Closing the app does not wait for this thread: it may end at any point.
    fn spawn_temp_sweep(&self) {
        let temp = Arc::clone(&self.temp);
        let shutdown = Arc::clone(&self.shutdown);
        let _ = thread::Builder::new()
            .name("lc-arch-sweep".into())
            .spawn(move || {
                let stop = || shutdown.load(Ordering::Acquire);
                crash::catch(|| temp.sweep(&read_clipboard_paths, &stop));
            });
    }

    fn read_item(&self, task: &PreviewTask) {
        let mut stage = None;
        let result = {
            let _current = begin_archive_read(&self.current, &task.archive, &task.cancel);
            // A request that was cancelled before this point is not aborted by anyone any more.
            if task.cancel.load(Ordering::Acquire) || self.shutdown.load(Ordering::Acquire) {
                return;
            }
            crash::catch(|| {
                extract_archive_entry_for_preview(
                    &self.temp,
                    &task.archive,
                    &task.inner_path,
                    task.password.as_deref(),
                    &task.cancel,
                    &mut stage,
                )
            })
            .unwrap_or_else(|| Err(archive_panic_error()))
        };
        // Deleted only now, because the I/O of a cancelled read above can be aborted.
        drop(stage);
        if let Ok(path) = &result {
            let path = std::path::PathBuf::from(path.to_os_string());
            if let (Some(dir), Ok(meta)) = (path.parent(), std::fs::metadata(&path)) {
                self.temp.used_view(dir, meta.len());
            }
        }
        if send_cancellable(
            &self.tx,
            JobEvent::ArchiveTempExtracted {
                tab_id: task.tab_id,
                request: task.request,
                archive: task.archive.clone(),
                inner_paths: vec![task.inner_path.clone()],
                intent: ArchiveTempIntent::QuickLook,
                result: result.map(|path| vec![path]),
            },
            &task.cancel,
            &self.shutdown,
        ) {
            wake_ui(&self.ui_hwnd, &self.wake_pending);
        }
    }
}

fn archive_panic_error() -> ArchiveError {
    ArchiveError::Other("An unexpected error occurred while reading the archive.".to_string())
}

struct BlockingQueue<T> {
    queue: Mutex<VecDeque<T>>,
    cv: Condvar,
    cap: usize,
}

impl<T> BlockingQueue<T> {
    fn new(cap: usize) -> Self {
        Self {
            queue: Mutex::new(VecDeque::with_capacity(cap)),
            cv: Condvar::new(),
            cap,
        }
    }
    fn push_collapse(&self, item: T, pred: impl Fn(&T) -> bool) -> Vec<T> {
        let mut evicted = Vec::new();
        if let Ok(mut g) = self.queue.lock() {
            g.retain(|existing| !pred(existing));
            while g.len() >= self.cap {
                if let Some(old) = g.pop_front() {
                    evicted.push(old);
                }
            }
            g.push_back(item);
            self.cv.notify_one();
        }
        evicted
    }
    fn remove_where(&self, pred: impl Fn(&T) -> bool) {
        if let Ok(mut g) = self.queue.lock() {
            g.retain(|existing| !pred(existing));
        }
    }
    fn wake_all(&self) {
        self.cv.notify_all();
    }
}

/// Small bounded icon + type-name cache (SPEC §5.6: 256 entries or 4 MiB).
pub struct IconCache {
    max_entries: usize,
    order: VecDeque<(String, u32)>,
    map: HashMap<(String, u32), (String, HICON)>,
}

impl IconCache {
    pub fn new() -> Self {
        Self {
            max_entries: 1024,
            order: VecDeque::with_capacity(256),
            map: HashMap::with_capacity(256),
        }
    }

    pub fn get(&self, ext_lower: &str, dpi: u32) -> Option<(&str, HICON)> {
        self.map
            .get(&(ext_lower.to_string(), dpi))
            .map(|(t, h)| (t.as_str(), *h))
    }

    pub fn insert(&mut self, ext_lower: String, dpi: u32, type_name: String, icon: HICON) {
        let key = (ext_lower, dpi);
        if self.map.contains_key(&key) {
            if !icon.0.is_null() {
                unsafe {
                    let _ = DestroyIcon(icon);
                }
            }
            return;
        }
        while self.order.len() >= self.max_entries {
            if let Some(old_key) = self.order.pop_front()
                && let Some((_, old_icon)) = self.map.remove(&old_key)
                && !old_icon.0.is_null()
            {
                unsafe {
                    let _ = DestroyIcon(old_icon);
                }
            }
        }
        self.order.push_back(key.clone());
        self.map.insert(key, (type_name, icon));
    }
}

impl Default for IconCache {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for IconCache {
    fn drop(&mut self) {
        for (_, (_, icon)) in self.map.drain() {
            if !icon.0.is_null() {
                unsafe {
                    let _ = DestroyIcon(icon);
                }
            }
        }
        let _ = DeleteObject;
    }
}

#[derive(Clone, Debug)]
struct IconRequest {
    cache_key: String,
    query_path: String,
    use_file_attrs: bool,
    is_dir: bool,
    dpi: u32,
    extra_large: bool,
}

struct ThumbBatch {
    tab_id: u64,
    nav_gen: u64,
    paths: Vec<(String, WidePath, bool)>,
    cancel: Arc<AtomicBool>,
}

struct ShellPropBatch {
    tab_id: u64,
    nav_gen: u64,
    props: Vec<(String, PROPERTYKEY)>,
    rows: Vec<(String, WidePath, bool)>,
    cancel: Arc<AtomicBool>,
}

fn process_shell_prop_batch(
    batch: &ShellPropBatch,
    tx: &SyncSender<JobEvent>,
    hwnd_raw: &AtomicU64,
    wake_pending: &AtomicBool,
    shutdown: &AtomicBool,
) {
    let mut chunk: Vec<(String, Vec<(String, String)>)> = Vec::with_capacity(8);
    for (cache_key, path, is_cloud) in &batch.rows {
        if batch.cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
            return;
        }
        let values = crash::catch(|| {
            #[cfg(test)]
            panic_if_test_tab(batch.tab_id);
            read_shell_properties_for_file(path, *is_cloud, &batch.props)
        })
        .unwrap_or_else(|| {
            // The same as for a file whose properties cannot be read.
            let empty = |(name, _): &(String, PROPERTYKEY)| (name.clone(), String::new());
            batch.props.iter().map(empty).collect()
        });
        if batch.cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
            return;
        }
        chunk.push((cache_key.clone(), values));
        if chunk.len() >= 8 {
            let items = std::mem::replace(&mut chunk, Vec::with_capacity(8));
            if send_cancellable(
                tx,
                JobEvent::ShellPropsReady {
                    tab_id: batch.tab_id,
                    nav_gen: batch.nav_gen,
                    items,
                },
                &batch.cancel,
                shutdown,
            ) {
                wake_ui(hwnd_raw, wake_pending);
            } else {
                return;
            }
        }
    }
    if !chunk.is_empty()
        && send_cancellable(
            tx,
            JobEvent::ShellPropsReady {
                tab_id: batch.tab_id,
                nav_gen: batch.nav_gen,
                items: chunk,
            },
            &batch.cancel,
            shutdown,
        )
    {
        wake_ui(hwnd_raw, wake_pending);
    }
}

fn decode_thumb_batch(
    factory: &mut Option<IWICImagingFactory>,
    batch: &ThumbBatch,
    tx: &SyncSender<JobEvent>,
    hw: &AtomicU64,
    wp: &AtomicBool,
    shutdown: &AtomicBool,
) {
    for (key, path, cloud_or_offline) in &batch.paths {
        if batch.cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
            return;
        }
        if factory.is_none() {
            *factory = create_wic_factory().ok();
        }
        let decoded = crash::catch(|| {
            #[cfg(test)]
            panic_if_test_tab(batch.tab_id);
            decode_best_thumbnail(factory.as_ref(), path, THUMB_EDGE, *cloud_or_offline)
        })
        .and_then(|res| res.ok().flatten());
        let (width, height, pixels) = match decoded {
            Some(bmp) => (bmp.width, bmp.height, Some(Arc::<[u8]>::from(bmp.bgra))),
            None => (0, 0, None),
        };
        if !send_cancellable(
            tx,
            JobEvent::ThumbnailReady {
                tab_id: batch.tab_id,
                nav_gen: batch.nav_gen,
                key: key.clone(),
                width,
                height,
                pixels,
            },
            &batch.cancel,
            shutdown,
        ) {
            return;
        }
        wake_ui(hw, wp);
    }
}

struct ComAptGuard(bool);

impl Drop for ComAptGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct WorkerGuard {
    counter: Arc<(Mutex<usize>, Condvar)>,
}

impl WorkerGuard {
    fn enter(counter: &Arc<(Mutex<usize>, Condvar)>) -> Self {
        let (lock, _cv) = &**counter;
        if let Ok(mut g) = lock.lock() {
            *g += 1;
        }
        Self {
            counter: Arc::clone(counter),
        }
    }
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        let (lock, cv) = &*self.counter;
        if let Ok(mut g) = lock.lock() {
            *g = g.saturating_sub(1);
            if *g == 0 {
                cv.notify_all();
            }
        }
    }
}

#[derive(Default, Debug)]
struct DrivesProbeState {
    running: bool,
    rerun_requested: bool,
}

impl DrivesProbeState {
    fn begin(&mut self, force_rerun: bool) -> bool {
        if self.running {
            if force_rerun {
                self.rerun_requested = true;
            }
            return false;
        }
        self.running = true;
        self.rerun_requested = false;
        true
    }

    fn finish_pass(&mut self, shutdown: bool) -> bool {
        if !shutdown && self.rerun_requested {
            self.rerun_requested = false;
            return true;
        }
        self.running = false;
        self.rerun_requested = false;
        false
    }
}

struct DrivesProbeGuard {
    state: Arc<Mutex<DrivesProbeState>>,
    completed: bool,
}

impl Drop for DrivesProbeGuard {
    fn drop(&mut self) {
        if !self.completed
            && let Ok(mut g) = self.state.lock()
        {
            g.running = false;
            g.rerun_requested = false;
        }
    }
}

pub struct JobRuntime {
    shutdown: Arc<AtomicBool>,
    ui_hwnd: Arc<AtomicU64>,
    wake_pending: Arc<AtomicBool>,
    ui_rx: Receiver<JobEvent>,
    ui_tx: SyncSender<JobEvent>,
    local_slot: Arc<BlockingQueue<ReadTask>>,
    virtual_queue: Arc<BlockingQueue<ReadTask>>,
    remote_queue: Arc<BlockingQueue<ReadTask>>,
    read_abort: Arc<ReadAbortSignal>,
    #[cfg(test)]
    abortable_threads: Vec<&'static str>,
    proj_slot: Arc<BlockingQueue<ProjectionTask>>,
    search_slot: Arc<BlockingQueue<QueuedSearchTask>>,
    icon_queue: Arc<BlockingQueue<IconRequest>>,
    thumb_slot: Arc<LatestSlot<ThumbBatch>>,
    thumb_cancel: Mutex<Option<(u64, Arc<AtomicBool>)>>,
    shell_prop_slot: Arc<LatestSlot<ShellPropBatch>>,
    shell_prop_cancel: Mutex<Option<(u64, Arc<AtomicBool>)>>,
    active_read_cancels: Mutex<HashMap<u64, Arc<AtomicBool>>>,
    active_proj_cancels: Mutex<HashMap<u64, Arc<AtomicBool>>>,
    active_search_cancels: Mutex<HashMap<u64, Arc<AtomicBool>>>,
    path_probes: Arc<PathProbes>,
    active_folder_size_cancels: Mutex<HashMap<u64, (u64, Arc<AtomicBool>)>>,
    probe_results: Arc<Mutex<VecDeque<AddressProbeResult>>>,
    sticky_dirty_paths: Arc<Mutex<Vec<WidePath>>>,
    sticky_unavailable_paths: Arc<Mutex<Vec<WidePath>>>,
    active_workers: Arc<(Mutex<usize>, Condvar)>,
    pending_icon_keys: Mutex<HashMap<(String, u32), bool>>,
    drives_probe_state: Arc<Mutex<DrivesProbeState>>,
    archive_temp: Arc<ArchiveTemp>,
    preview_slot: Arc<LatestSlot<PreviewTask>>,
    preview_requests: Mutex<PreviewRequests>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl JobRuntime {
    pub fn start(hwnd: HWND, metrics: Option<Arc<MetricsSink>>) -> Rc<Self> {
        let shutdown = Arc::new(AtomicBool::new(false));
        let ui_hwnd = Arc::new(AtomicU64::new(hwnd.0 as usize as u64));
        let wake_pending = Arc::new(AtomicBool::new(false));
        let (ui_tx, ui_rx) = mpsc::sync_channel::<JobEvent>(256);

        let local_slot = Arc::new(BlockingQueue::<ReadTask>::new(64));
        let virtual_queue = Arc::new(BlockingQueue::<ReadTask>::new(16));
        let remote_queue = Arc::new(BlockingQueue::<ReadTask>::new(16));
        let read_abort = Arc::new(ReadAbortSignal::default());
        let proj_slot = Arc::new(BlockingQueue::<ProjectionTask>::new(64));
        let search_slot = Arc::new(BlockingQueue::<QueuedSearchTask>::new(64));
        let icon_queue = Arc::new(BlockingQueue::<IconRequest>::new(256));
        let thumb_slot = Arc::new(LatestSlot::<ThumbBatch>::new());
        let shell_prop_slot = Arc::new(LatestSlot::<ShellPropBatch>::new());
        let active_workers = Arc::new((Mutex::new(0usize), Condvar::new()));

        let mut threads = Vec::new();

        // Directory readers, each serving its newest request first: 1 local thread, 2 for slow
        // local views (This PC, Recycle Bin, archives), 2 for paths that may hang (network,
        // removable).
        // `abortable` gets the threads whose blocked I/O `lc-read-abort` may abort.
        let mut abortable = Vec::new();
        for (name, lane, queue) in [
            ("lc-local-reader", ReadLane::Local, &local_slot),
            ("lc-virtual-reader-0", ReadLane::Virtual, &virtual_queue),
            ("lc-virtual-reader-1", ReadLane::Virtual, &virtual_queue),
            ("lc-remote-reader-0", ReadLane::Remote, &remote_queue),
            ("lc-remote-reader-1", ReadLane::Remote, &remote_queue),
        ] {
            let q = Arc::clone(queue);
            let sd = Arc::clone(&shutdown);
            let tx = ui_tx.clone();
            let hw = Arc::clone(&ui_hwnd);
            let wp = Arc::clone(&wake_pending);
            let met = metrics.clone();
            let wg = WorkerGuard::enter(&active_workers);
            let current = Arc::new(CurrentRead::default());
            let cur = Arc::clone(&current);
            let handle = thread::Builder::new()
                .name(name.into())
                .spawn(move || {
                    let _wg = wg;
                    loop {
                        let task = {
                            let mut g = q.queue.lock().unwrap();
                            while g.is_empty() && !sd.load(Ordering::Acquire) {
                                g = q.cv.wait(g).unwrap();
                            }
                            if sd.load(Ordering::Acquire) {
                                return;
                            }
                            g.pop_back()
                        };
                        if let Some(t) = task {
                            let _current = cur.begin(&t.cancel);
                            read_or_report_panic(&t, &tx, &hw, &wp, &sd, met.as_deref());
                        }
                    }
                })
                .expect("spawn directory reader");
            if lane.aborts_blocked_reads() {
                abortable.push(ReaderThread {
                    #[cfg(test)]
                    name,
                    thread: handle
                        .as_handle()
                        .try_clone_to_owned()
                        .expect("duplicate reader thread handle"),
                    current,
                });
            }
            threads.push(handle);
        }

        // Reads items out of archives for Quick Look, newest request only (1 thread)
        let archive_temp = Arc::new(ArchiveTemp::new(ArchiveTemp::default_base()));
        let preview_slot = Arc::new(LatestSlot::<PreviewTask>::new());
        {
            let current = Arc::new(CurrentRead::default());
            let worker = PreviewWorker {
                slot: Arc::clone(&preview_slot),
                temp: Arc::clone(&archive_temp),
                current: Arc::clone(&current),
                tx: ui_tx.clone(),
                ui_hwnd: Arc::clone(&ui_hwnd),
                wake_pending: Arc::clone(&wake_pending),
                shutdown: Arc::clone(&shutdown),
            };
            let wg = WorkerGuard::enter(&active_workers);
            let handle = thread::Builder::new()
                .name("lc-arch-preview".into())
                .spawn(move || {
                    let _wg = wg;
                    worker.run();
                })
                .expect("spawn archive preview worker");
            abortable.push(ReaderThread {
                #[cfg(test)]
                name: "lc-arch-preview",
                thread: handle
                    .as_handle()
                    .try_clone_to_owned()
                    .expect("duplicate preview thread handle"),
                current,
            });
            threads.push(handle);
        }

        #[cfg(test)]
        let abortable_threads = abortable.iter().map(|reader| reader.name).collect();

        // Frees readers stuck in I/O for a cancelled read (1 thread)
        {
            let signal = Arc::clone(&read_abort);
            let sd = Arc::clone(&shutdown);
            let wg = WorkerGuard::enter(&active_workers);
            threads.push(
                thread::Builder::new()
                    .name("lc-read-abort".into())
                    .spawn(move || {
                        let _wg = wg;
                        run_read_aborter(&abortable, &signal, &sd);
                    })
                    .expect("spawn read aborter"),
            );
        }

        // Projection worker (1 thread)
        {
            let slot = Arc::clone(&proj_slot);
            let sd = Arc::clone(&shutdown);
            let tx = ui_tx.clone();
            let hw = Arc::clone(&ui_hwnd);
            let wp = Arc::clone(&wake_pending);
            let wg = WorkerGuard::enter(&active_workers);
            threads.push(
                thread::Builder::new()
                    .name("lc-projection".into())
                    .spawn(move || {
                        let _wg = wg;
                        loop {
                            let task = {
                                let mut g = slot.queue.lock().unwrap();
                                while g.is_empty() && !sd.load(Ordering::Acquire) {
                                    g = slot.cv.wait(g).unwrap();
                                }
                                if sd.load(Ordering::Acquire) {
                                    return;
                                }
                                g.pop_front()
                            };
                            if let Some(t) = task {
                                if t.cancel.load(Ordering::Acquire) {
                                    continue;
                                }
                                let Some(projected) = crash::catch(|| run_projection(&t)) else {
                                    if send_cancellable(
                                        &tx,
                                        JobEvent::ProjectionFailed {
                                            tab_id: t.tab_id,
                                            nav_gen: t.nav_gen,
                                            view_rev: t.view_rev,
                                        },
                                        &t.cancel,
                                        &sd,
                                    ) {
                                        wake_ui(&hw, &wp);
                                    }
                                    continue;
                                };
                                let Some((ordered_indices, stats)) = projected else {
                                    continue;
                                };
                                if send_cancellable(
                                    &tx,
                                    JobEvent::Projection(ProjectionResult {
                                        tab_id: t.tab_id,
                                        nav_gen: t.nav_gen,
                                        view_rev: t.view_rev,
                                        ordered_indices,
                                        stats,
                                    }),
                                    &t.cancel,
                                    &sd,
                                ) {
                                    wake_ui(&hw, &wp);
                                    // The rows are on their way, and the UI thread never does this.
                                    crash::catch(|| t.snapshot.build_key_index());
                                }
                            }
                        }
                    })
                    .expect("spawn projection worker"),
            );
        }

        // Dedicated recursive search worker (1 thread; owns reusable EverythingIpcClient)
        {
            let slot = Arc::clone(&search_slot);
            let sd = Arc::clone(&shutdown);
            let tx = ui_tx.clone();
            let hw = Arc::clone(&ui_hwnd);
            let wp = Arc::clone(&wake_pending);
            let wg = WorkerGuard::enter(&active_workers);
            threads.push(
                thread::Builder::new()
                    .name("lc-search".into())
                    .spawn(move || {
                        let _wg = wg;
                        let mut ev_client = EverythingIpcClient::new();
                        loop {
                            let task = {
                                let mut g = slot.queue.lock().unwrap();
                                while g.is_empty() && !sd.load(Ordering::Acquire) {
                                    g = slot.cv.wait(g).unwrap();
                                }
                                if sd.load(Ordering::Acquire) {
                                    return;
                                }
                                g.pop_front()
                            };
                            if let Some(t) = task {
                                let done = crash::catch(|| {
                                    #[cfg(test)]
                                    panic_if_test_tab(t.task.tab_id);
                                    execute_search_task(&t, &mut ev_client, &tx, &hw, &wp, &sd);
                                });
                                if done.is_none() {
                                    ev_client = EverythingIpcClient::new();
                                    if send_cancellable(
                                        &tx,
                                        JobEvent::Search(SearchEvent::Error {
                                            tab_id: t.task.tab_id,
                                            nav_gen: t.task.nav_gen,
                                            search_gen: t.task.search_gen,
                                            message: "The search stopped after an unexpected \
                                                      error."
                                                .to_string(),
                                        }),
                                        &t.cancel,
                                        &sd,
                                    ) {
                                        wake_ui(&hw, &wp);
                                    }
                                }
                            }
                        }
                    })
                    .expect("spawn search worker"),
            );
        }

        // Icon/type metadata worker (1 thread)
        {
            let q = Arc::clone(&icon_queue);
            let sd = Arc::clone(&shutdown);
            let tx = ui_tx.clone();
            let hw = Arc::clone(&ui_hwnd);
            let wp = Arc::clone(&wake_pending);
            let wg = WorkerGuard::enter(&active_workers);
            threads.push(
                thread::Builder::new()
                    .name("lc-icon-meta".into())
                    .spawn(move || {
                        let _wg = wg;
                        let _com = ComAptGuard(
                            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok(),
                        );
                        let never_cancel = AtomicBool::new(false);
                        loop {
                            let item = {
                                let mut g = q.queue.lock().unwrap();
                                while g.is_empty() && !sd.load(Ordering::Acquire) {
                                    g = q.cv.wait(g).unwrap();
                                }
                                if sd.load(Ordering::Acquire) {
                                    return;
                                }
                                g.pop_front()
                            };
                            if let Some(req) = item {
                                // Without an answer this icon would count as pending for ever.
                                let info = crash::catch(|| {
                                    #[cfg(test)]
                                    assert!(req.cache_key != "test:panic", "test icon panic");
                                    resolve_type_and_icon_off_thread(&req)
                                })
                                .unwrap_or_else(|| IconTypeInfo {
                                    ext_key: req.cache_key.clone(),
                                    type_name: default_type_name(req.is_dir),
                                    icon: 0,
                                    dpi: req.dpi,
                                });
                                if send_cancellable(
                                    &tx,
                                    JobEvent::IconResolved(info),
                                    &never_cancel,
                                    &sd,
                                ) {
                                    wake_ui(&hw, &wp);
                                }
                            }
                        }
                    })
                    .expect("spawn icon worker"),
            );
        }

        {
            let slot = Arc::clone(&thumb_slot);
            let sd = Arc::clone(&shutdown);
            let tx = ui_tx.clone();
            let hw = Arc::clone(&ui_hwnd);
            let wp = Arc::clone(&wake_pending);
            let wg = WorkerGuard::enter(&active_workers);
            threads.push(
                thread::Builder::new()
                    .name("lc-thumb".into())
                    .spawn(move || {
                        let _wg = wg;
                        let _com = ComAptGuard(
                            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok(),
                        );
                        let mut factory = create_wic_factory().ok();
                        loop {
                            let batch = {
                                let mut g = slot.state.lock().unwrap();
                                while g.is_none() && !sd.load(Ordering::Acquire) {
                                    g = slot.cv.wait(g).unwrap();
                                }
                                if sd.load(Ordering::Acquire) {
                                    return;
                                }
                                g.take()
                            };
                            if let Some(batch) = batch {
                                decode_thumb_batch(&mut factory, &batch, &tx, &hw, &wp, &sd);
                            }
                        }
                    })
                    .expect("spawn thumbnail worker"),
            );
        }

        // Lazy shell property worker (1 thread)
        {
            let slot = Arc::clone(&shell_prop_slot);
            let sd = Arc::clone(&shutdown);
            let tx = ui_tx.clone();
            let hw = Arc::clone(&ui_hwnd);
            let wp = Arc::clone(&wake_pending);
            let wg = WorkerGuard::enter(&active_workers);
            threads.push(
                thread::Builder::new()
                    .name("lc-shell-props".into())
                    .spawn(move || {
                        let _wg = wg;
                        let _com = ComAptGuard(
                            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok(),
                        );
                        loop {
                            let batch = {
                                let mut g = slot.state.lock().unwrap();
                                while g.is_none() && !sd.load(Ordering::Acquire) {
                                    g = slot.cv.wait(g).unwrap();
                                }
                                if sd.load(Ordering::Acquire) {
                                    return;
                                }
                                g.take()
                            };
                            if let Some(batch) = batch {
                                process_shell_prop_batch(&batch, &tx, &hw, &wp, &sd);
                            }
                        }
                    })
                    .expect("spawn shell property worker"),
            );
        }

        Rc::new(Self {
            shutdown,
            ui_hwnd,
            wake_pending,
            ui_rx,
            ui_tx,
            local_slot,
            virtual_queue,
            remote_queue,
            read_abort,
            #[cfg(test)]
            abortable_threads,
            proj_slot,
            search_slot,
            icon_queue,
            thumb_slot,
            thumb_cancel: Mutex::new(None),
            shell_prop_slot,
            shell_prop_cancel: Mutex::new(None),
            active_read_cancels: Mutex::new(HashMap::new()),
            active_proj_cancels: Mutex::new(HashMap::new()),
            active_search_cancels: Mutex::new(HashMap::new()),
            path_probes: Arc::new(PathProbes::default()),
            active_folder_size_cancels: Mutex::new(HashMap::new()),
            probe_results: Arc::new(Mutex::new(VecDeque::new())),
            sticky_dirty_paths: Arc::new(Mutex::new(Vec::new())),
            sticky_unavailable_paths: Arc::new(Mutex::new(Vec::new())),
            active_workers,
            pending_icon_keys: Mutex::new(HashMap::new()),
            drives_probe_state: Arc::new(Mutex::new(DrivesProbeState::default())),
            archive_temp,
            preview_slot,
            preview_requests: Mutex::new(PreviewRequests::default()),
            threads: Mutex::new(threads),
        })
    }

    pub fn spawn_known_folders_discovery(&self) {
        let tx = self.ui_tx.clone();
        let hw = Arc::clone(&self.ui_hwnd);
        let wp = Arc::clone(&self.wake_pending);
        let sd = Arc::clone(&self.shutdown);
        let wg = WorkerGuard::enter(&self.active_workers);
        let _ = thread::Builder::new()
            .name("lc-known-folders".into())
            .spawn(move || {
                let _wg = wg;
                let seeds = query_default_pinned_folders();
                let never_cancel = AtomicBool::new(false);
                if send_cancellable(&tx, JobEvent::KnownFolders(seeds), &never_cancel, &sd) {
                    wake_ui(&hw, &wp);
                }
            });
    }

    pub fn spawn_drives_discovery(&self) {
        self.request_drives_discovery(false);
    }

    /// Probes drive labels, capacities, and USB bus status off the UI thread, coalescing concurrent callers.
    pub fn request_drives_discovery(&self, force_rerun: bool) {
        if self.shutdown.load(Ordering::Acquire) {
            return;
        }
        let Ok(mut state) = self.drives_probe_state.lock() else {
            return;
        };
        if !state.begin(force_rerun) {
            return;
        }
        drop(state);

        let probe_state = Arc::clone(&self.drives_probe_state);
        let probe_guard = DrivesProbeGuard {
            state: Arc::clone(&probe_state),
            completed: false,
        };
        let tx = self.ui_tx.clone();
        let hw = Arc::clone(&self.ui_hwnd);
        let wp = Arc::clone(&self.wake_pending);
        let sd = Arc::clone(&self.shutdown);
        let wg = WorkerGuard::enter(&self.active_workers);
        let _ = thread::Builder::new()
            .name("lc-drives".into())
            .spawn(move || {
                let mut probe_guard = probe_guard;
                let _wg = wg;
                'probe_loop: loop {
                    if sd.load(Ordering::Acquire) {
                        break;
                    }
                    let mut drives = enumerate_drives();
                    let never_cancel = AtomicBool::new(false);
                    if !send_cancellable(
                        &tx,
                        JobEvent::DrivesLoaded(drives.clone()),
                        &never_cancel,
                        &sd,
                    ) {
                        break 'probe_loop;
                    }
                    wake_ui(&hw, &wp);
                    for index in 0..drives.len() {
                        if sd.load(Ordering::Acquire) {
                            break 'probe_loop;
                        }
                        let should_probe =
                            should_probe_media(drives[index].drive_type, drives[index].letter());
                        probe_drive_details(&mut drives[index]);
                        if !should_probe {
                            continue;
                        }
                        if !send_cancellable(
                            &tx,
                            JobEvent::DrivesLoaded(drives.clone()),
                            &never_cancel,
                            &sd,
                        ) {
                            break 'probe_loop;
                        }
                        wake_ui(&hw, &wp);
                    }
                    let rerun = probe_state
                        .lock()
                        .is_ok_and(|mut g| g.finish_pass(sd.load(Ordering::Acquire)));
                    if !rerun {
                        probe_guard.completed = true;
                        break;
                    }
                }
            });
    }

    pub fn cancel_thumbnails(&self) {
        if let Ok(mut guard) = self.thumb_cancel.lock()
            && let Some((_, prev)) = guard.take()
        {
            prev.store(true, Ordering::Release);
        }
        if let Ok(mut g) = self.thumb_slot.state.lock() {
            *g = None;
        }
    }

    pub fn request_thumbnails(
        &self,
        tab_id: u64,
        nav_gen: u64,
        paths: Vec<(String, WidePath, bool)>,
    ) {
        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut guard) = self.thumb_cancel.lock() {
            if let Some((_, prev)) = guard.take() {
                prev.store(true, Ordering::Release);
            }
            *guard = Some((tab_id, Arc::clone(&cancel)));
        }
        self.thumb_slot.replace(ThumbBatch {
            tab_id,
            nav_gen,
            paths,
            cancel,
        });
    }

    pub fn request_columns_catalog(&self) {
        let tx = self.ui_tx.clone();
        let hw = Arc::clone(&self.ui_hwnd);
        let wp = Arc::clone(&self.wake_pending);
        let sd = Arc::clone(&self.shutdown);
        let wg = WorkerGuard::enter(&self.active_workers);
        let _ = thread::Builder::new()
            .name("lc-col-catalog".into())
            .spawn(move || {
                let _wg = wg;
                if sd.load(Ordering::Acquire) {
                    return;
                }
                let catalog = enumerate_os_column_descriptors();
                let never_cancel = AtomicBool::new(false);
                if send_cancellable(
                    &tx,
                    JobEvent::ColumnsCatalogLoaded(catalog),
                    &never_cancel,
                    &sd,
                ) {
                    wake_ui(&hw, &wp);
                }
            });
    }

    pub fn cancel_shell_props(&self) {
        if let Ok(mut guard) = self.thumb_cancel.lock()
            && let Some((_, f)) = guard.take()
        {
            f.store(true, Ordering::Release);
        }
        if let Ok(mut guard) = self.shell_prop_cancel.lock()
            && let Some((_, prev)) = guard.take()
        {
            prev.store(true, Ordering::Release);
        }
        if let Ok(mut g) = self.shell_prop_slot.state.lock() {
            *g = None;
        }
    }

    pub fn request_shell_props(
        &self,
        tab_id: u64,
        nav_gen: u64,
        props: Vec<(String, PROPERTYKEY)>,
        rows: Vec<(String, WidePath, bool)>,
    ) {
        if props.is_empty() || rows.is_empty() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut guard) = self.thumb_cancel.lock()
            && let Some((_, f)) = guard.take()
        {
            f.store(true, Ordering::Release);
        }
        if let Ok(mut guard) = self.shell_prop_cancel.lock() {
            if let Some((_, prev)) = guard.take() {
                prev.store(true, Ordering::Release);
            }
            *guard = Some((tab_id, Arc::clone(&cancel)));
        }
        self.shell_prop_slot.replace(ShellPropBatch {
            tab_id,
            nav_gen,
            props,
            rows,
            cancel,
        });
    }

    pub fn spawn_eject(&self, root: WidePath) {
        let tx = self.ui_tx.clone();
        let hw = Arc::clone(&self.ui_hwnd);
        let wp = Arc::clone(&self.wake_pending);
        let sd = Arc::clone(&self.shutdown);
        let wg = WorkerGuard::enter(&self.active_workers);
        let _ = thread::Builder::new()
            .name("lc-eject".into())
            .spawn(move || {
                let _wg = wg;
                let message = if sd.load(Ordering::Acquire) {
                    Some("LightCommander is closing.".to_string())
                } else {
                    crash::catch(|| eject_drive_root(&root).err()).unwrap_or_else(|| {
                        Some("Ejecting stopped after an unexpected error.".to_string())
                    })
                };
                let never_cancel = AtomicBool::new(false);
                if send_cancellable(
                    &tx,
                    JobEvent::EjectFinished { root, message },
                    &never_cancel,
                    &sd,
                ) {
                    wake_ui(&hw, &wp);
                }
            });
    }

    pub fn spawn_tree_children(&self, node_id: u64, dir: WidePath, offset: usize) {
        self.spawn_tree_children_with_visibility(node_id, dir, offset, false, false);
    }

    pub fn spawn_tree_children_with_visibility(
        &self,
        node_id: u64,
        dir: WidePath,
        offset: usize,
        show_hidden: bool,
        show_protected_system: bool,
    ) {
        let tx = self.ui_tx.clone();
        let hw = Arc::clone(&self.ui_hwnd);
        let wp = Arc::clone(&self.wake_pending);
        let sd = Arc::clone(&self.shutdown);
        let cancel = Arc::new(AtomicBool::new(false));
        let wg = WorkerGuard::enter(&self.active_workers);
        let _ = thread::Builder::new()
            .name("lc-tree-load".into())
            .spawn(move || {
                let _wg = wg;
                if let Ok((children, has_more)) = enumerate_tree_children(
                    &dir,
                    offset,
                    TREE_PAGE_SIZE,
                    show_hidden,
                    show_protected_system,
                    &cancel,
                ) {
                    let next_offset = offset + children.len();
                    if send_cancellable(
                        &tx,
                        JobEvent::TreeChildren(TreeChildrenResult {
                            node_id,
                            offset,
                            children,
                            has_more,
                            next_offset,
                        }),
                        &cancel,
                        &sd,
                    ) {
                        wake_ui(&hw, &wp);
                    }
                }
            });
    }

    fn preview_requests(&self) -> std::sync::MutexGuard<'_, PreviewRequests> {
        self.preview_requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Reads an item out of an archive for Quick Look, in place of the item asked for before.
    /// Returns false if just this item is being read already.
    pub fn request_archive_preview(
        &self,
        tab_id: u64,
        archive: WidePath,
        inner_path: String,
        password: Option<String>,
    ) -> bool {
        let mut requests = self.preview_requests();
        if requests.current.as_ref().is_some_and(|c| {
            !c.answered
                && c.tab_id == tab_id
                && c.archive == archive
                && c.inner_path == inner_path
                && c.password == password
        }) {
            return false;
        }
        self.drop_preview_request(&mut requests);
        requests.last += 1;
        let request = requests.last;
        let cancel = Arc::new(AtomicBool::new(false));
        requests.current = Some(PreviewRequest {
            request,
            tab_id,
            archive: archive.clone(),
            inner_path: inner_path.clone(),
            password: password.clone(),
            cancel: Arc::clone(&cancel),
            answered: false,
        });
        self.preview_slot.replace(PreviewTask {
            request,
            tab_id,
            archive,
            inner_path,
            password,
            cancel,
        });
        true
    }

    fn drop_preview_request(&self, requests: &mut PreviewRequests) {
        if let Some(old) = requests.current.take() {
            old.cancel.store(true, Ordering::Release);
            self.preview_slot.clear();
            self.read_abort.notify();
        }
    }

    /// Nothing may be shown any more for the last `request_archive_preview`. Returns whether it
    /// was still waiting for its answer.
    pub fn cancel_archive_preview(&self) -> bool {
        let mut requests = self.preview_requests();
        let waiting = requests.current.as_ref().is_some_and(|c| !c.answered);
        self.drop_preview_request(&mut requests);
        waiting
    }

    pub fn archive_preview_pending(&self) -> bool {
        let requests = self.preview_requests();
        requests.current.as_ref().is_some_and(|c| !c.answered)
    }

    /// Whether `request` is the last one and was not cancelled.
    pub fn is_current_archive_preview(&self, request: u64) -> bool {
        let requests = self.preview_requests();
        requests
            .current
            .as_ref()
            .is_some_and(|c| c.request == request)
    }

    /// Call this when the answer to `request` arrives. It may only be used if this returns true.
    pub fn accept_archive_preview(&self, request: u64) -> bool {
        let mut requests = self.preview_requests();
        match &mut requests.current {
            Some(c) if c.request == request => {
                c.answered = true;
                true
            }
            _ => false,
        }
    }

    /// Extract archive entry/entries into temp files off the UI thread so Open, Copy,
    /// and Quick Look inside `.zip`/`.7z`/`.tar` archives never stall the UI message pump
    /// and remain distinct across password retries (BL-005).
    pub fn spawn_extract_archive_temp(
        &self,
        tab_id: u64,
        archive: WidePath,
        inner_paths: Vec<String>,
        password: Option<String>,
        intent: ArchiveTempIntent,
    ) {
        if intent == ArchiveTempIntent::QuickLook {
            if let Some(first) = inner_paths.into_iter().next() {
                self.request_archive_preview(tab_id, archive, first, password);
            }
            return;
        }
        let tx = self.ui_tx.clone();
        let hw = Arc::clone(&self.ui_hwnd);
        let wp = Arc::clone(&self.wake_pending);
        let sd = Arc::clone(&self.shutdown);
        let temp = Arc::clone(&self.archive_temp);
        let wg = WorkerGuard::enter(&self.active_workers);
        let _ = thread::Builder::new()
            .name("lc-arch-temp".into())
            .spawn(move || {
                let _wg = wg;
                if sd.load(Ordering::Acquire) {
                    return;
                }
                let result = crash::catch(|| {
                    if intent == ArchiveTempIntent::Copy {
                        return extract_archive_entries_for_clipboard(
                            &temp,
                            &archive,
                            &inner_paths,
                            password.as_deref(),
                            &sd,
                        );
                    }
                    let Some(first) = inner_paths.first() else {
                        return Err(ArchiveError::Other("No archive item selected.".to_string()));
                    };
                    extract_archive_entry_for_open(&temp, &archive, first, password.as_deref(), &sd)
                        .map(|p| vec![p])
                })
                .unwrap_or_else(|| Err(archive_panic_error()));
                let never_cancel = AtomicBool::new(false);
                if send_cancellable(
                    &tx,
                    JobEvent::ArchiveTempExtracted {
                        tab_id,
                        request: 0,
                        archive,
                        inner_paths,
                        intent,
                        result,
                    },
                    &never_cancel,
                    &sd,
                ) {
                    wake_ui(&hw, &wp);
                }
            });
    }

    fn probe_folder_recovery_target(path: &WidePath) -> Option<Location> {
        let ext = path.to_extended_wide_z();
        let attrs = unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) };
        if attrs != INVALID_FILE_ATTRIBUTES {
            return None;
        }
        let mut ancestor = path.parent();
        while let Some(cand) = ancestor {
            let cext = cand.to_extended_wide_z();
            let cattrs = unsafe { GetFileAttributesW(PCWSTR(cext.as_ptr())) };
            if cattrs != INVALID_FILE_ATTRIBUTES && (cattrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
                return Some(Location::FsPath(cand));
            }
            ancestor = cand.parent();
        }
        Some(Location::ThisPc)
    }

    /// Probe whether `path` disappeared and walk ancestors off the UI thread (BL-006).
    pub fn spawn_folder_recovery_probe(&self, tab_id: u64, nav_gen: u64, path: WidePath) {
        let tx = self.ui_tx.clone();
        let hw = Arc::clone(&self.ui_hwnd);
        let wp = Arc::clone(&self.wake_pending);
        let sd = Arc::clone(&self.shutdown);
        let wg = WorkerGuard::enter(&self.active_workers);
        let _ = thread::Builder::new()
            .name("lc-dir-recover".into())
            .spawn(move || {
                let _wg = wg;
                if sd.load(Ordering::Acquire) {
                    return;
                }
                let target = Self::probe_folder_recovery_target(&path);
                let never_cancel = AtomicBool::new(false);
                if send_cancellable(
                    &tx,
                    JobEvent::FolderRecoveryProbed {
                        tab_id,
                        nav_gen,
                        original_path: path,
                        target,
                    },
                    &never_cancel,
                    &sd,
                ) {
                    wake_ui(&hw, &wp);
                }
            });
    }

    /// Enumerate breadcrumb sibling folders off the UI thread with cancellation support (BL-006).
    pub fn spawn_breadcrumb_children(
        &self,
        req_gen: u64,
        dir: WidePath,
        sep_rect: windows::Win32::Foundation::RECT,
        show_hidden: bool,
        show_protected: bool,
        cancel: Arc<AtomicBool>,
    ) {
        let tx = self.ui_tx.clone();
        let hw = Arc::clone(&self.ui_hwnd);
        let wp = Arc::clone(&self.wake_pending);
        let sd = Arc::clone(&self.shutdown);
        let wg = WorkerGuard::enter(&self.active_workers);
        let _ = thread::Builder::new()
            .name("lc-bread-enum".into())
            .spawn(move || {
                let _wg = wg;
                if sd.load(Ordering::Acquire) || cancel.load(Ordering::Acquire) {
                    return;
                }
                let mut children = Vec::new();
                let mut has_more = false;
                if let Ok((entries, more)) = crate::fs::tree_loader::enumerate_tree_children(
                    &dir,
                    0,
                    200,
                    show_hidden,
                    show_protected,
                    &cancel,
                ) {
                    has_more = more;
                    for e in entries {
                        children.push((e.name, Location::FsPath(e.path)));
                    }
                }
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                if send_cancellable(
                    &tx,
                    JobEvent::BreadcrumbChildrenLoaded {
                        req_gen,
                        parent_dir: dir,
                        sep_rect,
                        children,
                        has_more,
                    },
                    &cancel,
                    &sd,
                ) {
                    wake_ui(&hw, &wp);
                }
            });
    }

    /// Cancel any in-flight on-demand folder size computation for `tab_id`.
    pub fn cancel_folder_sizes(&self, tab_id: u64) {
        if let Ok(mut map) = self.active_folder_size_cancels.lock()
            && let Some((_, flag)) = map.remove(&tab_id)
        {
            flag.store(true, Ordering::Release);
        }
    }

    /// Whether results tagged `nav_gen` come from the tab's current folder size run. A refresh
    /// raises the tab's own `nav_gen` but keeps the run, so the two must not be compared.
    pub fn is_current_folder_size_run(&self, tab_id: u64, nav_gen: u64) -> bool {
        self.active_folder_size_cancels
            .lock()
            .is_ok_and(|map| map.get(&tab_id).is_some_and(|(run, _)| *run == nav_gen))
    }

    /// Compute on-demand recursive sizes for `folder_names` inside `dir` off the UI thread,
    /// using safe non-name-surrogate BFS (measures OneDrive folders, never follows junctions/symlinks),
    /// streaming `JobEvent::FolderSizeComputed` per folder followed by `JobEvent::FolderSizesDone`.
    pub fn request_folder_sizes(
        &self,
        tab_id: u64,
        nav_gen: u64,
        dir: WidePath,
        folder_names: Vec<Vec<u16>>,
    ) {
        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut map) = self.active_folder_size_cancels.lock()
            && let Some((_, prev)) = map.insert(tab_id, (nav_gen, Arc::clone(&cancel)))
        {
            prev.store(true, Ordering::Release);
        }
        if folder_names.is_empty() {
            return;
        }
        let tx = self.ui_tx.clone();
        let hw = Arc::clone(&self.ui_hwnd);
        let wp = Arc::clone(&self.wake_pending);
        let sd = Arc::clone(&self.shutdown);
        let wg = WorkerGuard::enter(&self.active_workers);
        let _ = thread::Builder::new()
            .name("lc-folder-sizes".into())
            .spawn(move || {
                let _wg = wg;
                for name in folder_names {
                    if cancel.load(Ordering::Acquire) || sd.load(Ordering::Acquire) {
                        return;
                    }
                    let child_dir = dir.join_child(&name);
                    let Some(bytes) = measure_dir_bytes_no_surrogate(&child_dir, &cancel, &sd)
                    else {
                        return;
                    };
                    let key = EntryKey::from_slice(&name);
                    if !send_cancellable(
                        &tx,
                        JobEvent::FolderSizeComputed {
                            tab_id,
                            nav_gen,
                            key,
                            bytes,
                        },
                        &cancel,
                        &sd,
                    ) {
                        return;
                    }
                    wake_ui(&hw, &wp);
                }
                if send_cancellable(
                    &tx,
                    JobEvent::FolderSizesDone { tab_id, nav_gen },
                    &cancel,
                    &sd,
                ) {
                    wake_ui(&hw, &wp);
                }
            });
    }

    pub fn start_watcher(&self, dir: WidePath) -> Option<DirWatcher> {
        struct JobWatcherSink {
            tx: SyncSender<JobEvent>,
            hw: Arc<AtomicU64>,
            wp: Arc<AtomicBool>,
            sticky_dirty: Arc<Mutex<Vec<WidePath>>>,
            sticky_unavailable: Arc<Mutex<Vec<WidePath>>>,
        }
        impl WatcherSink for JobWatcherSink {
            fn on_dirty(&self, path: WidePath, _full_rescan: bool) {
                push_unique_path(&self.sticky_dirty, &path);
                let _ = self.tx.try_send(JobEvent::WatcherDirty { path });
                wake_ui(&self.hw, &self.wp);
            }
            fn on_unavailable(&self, path: WidePath) {
                push_unique_path(&self.sticky_unavailable, &path);
                let _ = self.tx.try_send(JobEvent::WatcherUnavailable { path });
                wake_ui(&self.hw, &self.wp);
            }
        }
        DirWatcher::start(
            dir,
            Arc::new(JobWatcherSink {
                tx: self.ui_tx.clone(),
                hw: Arc::clone(&self.ui_hwnd),
                wp: Arc::clone(&self.wake_pending),
                sticky_dirty: Arc::clone(&self.sticky_dirty_paths),
                sticky_unavailable: Arc::clone(&self.sticky_unavailable_paths),
            }),
        )
    }

    pub fn drain_watcher_dirty(&self) -> Vec<WidePath> {
        self.sticky_dirty_paths
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default()
    }

    pub fn drain_watcher_unavailable(&self) -> Vec<WidePath> {
        self.sticky_unavailable_paths
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default()
    }

    pub fn path_probes(&self) -> Arc<PathProbes> {
        Arc::clone(&self.path_probes)
    }

    pub fn request_address_probe(&self, tab_id: u64, probe_gen: u64, path: WidePath) {
        let results = Arc::clone(&self.probe_results);
        let hw = Arc::clone(&self.ui_hwnd);
        let wp = Arc::clone(&self.wake_pending);
        let probed = path.clone();
        let step = ProbeStep::new(&probed, move |cancel| {
            let attrs = file_attributes(&path);
            if cancel.load(Ordering::Acquire) {
                return None;
            }
            let (resolved_dir, reveal_key) = if attrs != INVALID_FILE_ATTRIBUTES
                && (attrs & FILE_ATTRIBUTE_DIRECTORY.0) == 0
                && let Some(parent) = path.parent()
            {
                (parent, Some(EntryKey::from_slice(path.file_name_u16())))
            } else {
                (path.clone(), None)
            };
            if let Ok(mut q) = results.lock() {
                q.retain(|r| r.tab_id != tab_id);
                q.push_back(AddressProbeResult {
                    tab_id,
                    probe_gen,
                    input_path: path,
                    resolved_dir,
                    reveal_key,
                });
            }
            wake_ui(&hw, &wp);
            None
        });
        self.path_probes.request(ProbeKey::Tab(tab_id), step);
    }

    /// Finds out whether the shortcut `link` leads to a folder. It is read first, and its target
    /// is then looked up as a path of its own: that may be the only one that is offline.
    pub fn request_link_probe(&self, tab_id: u64, probe_gen: u64, link: WidePath) {
        let send = self.probe_event_sender();
        let probed = link.clone();
        let step = ProbeStep::new(&probed, move |cancel| {
            let answer = move |folder, cancel: &AtomicBool| {
                send(
                    JobEvent::LinkResolved {
                        tab_id,
                        probe_gen,
                        folder,
                    },
                    cancel,
                );
            };
            let Some(target) = read_shortcut_target(&link) else {
                answer(None, cancel);
                return None;
            };
            let probed = target.clone();
            Some(ProbeStep::new(&probed, move |cancel| {
                let attrs = file_attributes(&target);
                let is_dir =
                    attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                answer(is_dir.then_some(target), cancel);
                None
            }))
        });
        self.path_probes.request(ProbeKey::Tab(tab_id), step);
    }

    /// Finds out whether the text on the clipboard is the path of an existing folder. Reading it
    /// waits for the program that copied it, so that has a place of its own among the lookups.
    pub fn request_clipboard_folder(&self) {
        let send = self.probe_event_sender();
        let step = ProbeStep::new(&WidePath::from_str_lossless("clipboard"), move |_| {
            let (text, number) = read_clipboard_text()?;
            let folder = folder_path_in_text(&text)?;
            let probed = folder.clone();
            Some(ProbeStep::new(&probed, move |cancel| {
                let attrs = file_attributes(&folder);
                if attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
                    send(JobEvent::ClipboardFolder { folder, number }, cancel);
                }
                None
            }))
        });
        self.path_probes.request(ProbeKey::Clipboard, step);
    }

    /// Runs `find`, which looks at `path` and its parents, and delivers what it returns.
    pub fn request_tab_probe(
        &self,
        tab_id: u64,
        path: &WidePath,
        find: impl FnOnce() -> JobEvent + Send + 'static,
    ) {
        let send = self.probe_event_sender();
        let step = ProbeStep::new(path, move |cancel| {
            send(find(), cancel);
            None
        });
        self.path_probes.request(ProbeKey::Tab(tab_id), step);
    }

    fn probe_event_sender(&self) -> impl FnOnce(JobEvent, &AtomicBool) + Send + 'static {
        let tx = self.ui_tx.clone();
        let hw = Arc::clone(&self.ui_hwnd);
        let wp = Arc::clone(&self.wake_pending);
        let sd = Arc::clone(&self.shutdown);
        move |event, cancel| {
            if send_cancellable(&tx, event, cancel, &sd) {
                wake_ui(&hw, &wp);
            }
        }
    }

    pub fn cancel_address_probe(&self, tab_id: u64) {
        self.path_probes.cancel(ProbeKey::Tab(tab_id));
        if let Ok(mut q) = self.probe_results.lock() {
            q.retain(|r| r.tab_id != tab_id);
        }
    }

    pub fn pop_address_probe(&self) -> Option<AddressProbeResult> {
        self.probe_results.lock().ok()?.pop_front()
    }

    /// Remove the tab's queued read from every lane: a tab can move between lanes, and dead
    /// entries would otherwise push live ones out of a bounded queue.
    fn remove_queued_reads(&self, tab_id: u64) {
        for queue in [&self.local_slot, &self.virtual_queue, &self.remote_queue] {
            queue.remove_where(|t| t.tab_id == tab_id);
        }
    }

    /// Cancel the work that belongs to the tab's current listing. Folder sizes are left alone,
    /// because a refresh of the same folder also comes through here: call `cancel_folder_sizes`
    /// when the tab leaves the folder or closes.
    pub fn cancel_tab(&self, tab_id: u64) {
        if let Ok(mut map) = self.active_read_cancels.lock()
            && let Some(flag) = map.remove(&tab_id)
        {
            flag.store(true, Ordering::Release);
            self.read_abort.notify();
        }
        if let Ok(mut map) = self.active_proj_cancels.lock()
            && let Some(flag) = map.remove(&tab_id)
        {
            flag.store(true, Ordering::Release);
        }
        self.cancel_search(tab_id);
        self.cancel_address_probe(tab_id);
        if let Ok(mut guard) = self.thumb_cancel.lock()
            && guard.as_ref().is_some_and(|(id, _)| *id == tab_id)
            && let Some((_, flag)) = guard.take()
        {
            flag.store(true, Ordering::Release);
        }
        if let Ok(mut guard) = self.shell_prop_cancel.lock()
            && guard.as_ref().is_some_and(|(id, _)| *id == tab_id)
            && let Some((_, flag)) = guard.take()
        {
            flag.store(true, Ordering::Release);
        }
        self.remove_queued_reads(tab_id);
        self.proj_slot.remove_where(|t| t.tab_id == tab_id);
    }

    pub fn request_read(
        &self,
        tab_id: u64,
        nav_gen: u64,
        location: Location,
        fake_mode: Option<FakeMode>,
    ) {
        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut map) = self.active_read_cancels.lock()
            && let Some(prev) = map.insert(tab_id, Arc::clone(&cancel))
        {
            prev.store(true, Ordering::Release);
            self.read_abort.notify();
        }

        let queue = match read_lane(&location, fake_mode.as_ref()) {
            ReadLane::Local => &self.local_slot,
            ReadLane::Virtual => &self.virtual_queue,
            ReadLane::Remote => &self.remote_queue,
        };
        self.remove_queued_reads(tab_id);
        let _ = queue.push_collapse(
            ReadTask {
                tab_id,
                nav_gen,
                location,
                cancel,
                fake_mode,
            },
            |existing| existing.tab_id == tab_id,
        );
    }

    pub fn request_search(&self, task: SearchTask) {
        let cancel = Arc::new(AtomicBool::new(false));
        let tab_id = task.tab_id;
        if let Ok(mut map) = self.active_search_cancels.lock()
            && let Some(prev) = map.insert(tab_id, Arc::clone(&cancel))
        {
            prev.store(true, Ordering::Release);
        }
        let _ = self
            .search_slot
            .push_collapse(QueuedSearchTask { task, cancel }, |existing| {
                existing.task.tab_id == tab_id
            });
    }

    pub fn cancel_search(&self, tab_id: u64) {
        if let Ok(mut map) = self.active_search_cancels.lock()
            && let Some(flag) = map.remove(&tab_id)
        {
            flag.store(true, Ordering::Release);
        }
        self.search_slot.remove_where(|t| t.task.tab_id == tab_id);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn request_projection(
        &self,
        tab_id: u64,
        nav_gen: u64,
        view_rev: u64,
        snapshot: Arc<DirSnapshot>,
        query: CompiledQuery,
        show_hidden: bool,
        show_protected_system: bool,
        sort: SortSpec,
    ) {
        self.request_projection_with_context(
            tab_id,
            nav_gen,
            view_rev,
            snapshot,
            query,
            show_hidden,
            show_protected_system,
            sort,
            None,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn request_projection_with_context(
        &self,
        tab_id: u64,
        nav_gen: u64,
        view_rev: u64,
        snapshot: Arc<DirSnapshot>,
        query: CompiledQuery,
        show_hidden: bool,
        show_protected_system: bool,
        sort: SortSpec,
        folder_sizes: Option<Arc<HashMap<EntryKey, u64>>>,
        type_names: Option<Arc<HashMap<String, String>>>,
    ) {
        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut map) = self.active_proj_cancels.lock()
            && let Some(prev) = map.insert(tab_id, Arc::clone(&cancel))
        {
            prev.store(true, Ordering::Release);
        }
        let _ = self.proj_slot.push_collapse(
            ProjectionTask {
                tab_id,
                nav_gen,
                view_rev,
                snapshot,
                query,
                show_hidden,
                show_protected_system,
                sort,
                folder_sizes,
                type_names,
                cached_base_sorted: None,
                cancel,
            },
            |existing| existing.tab_id == tab_id,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn request_cached_filter_projection(
        &self,
        tab_id: u64,
        nav_gen: u64,
        view_rev: u64,
        snapshot: Arc<DirSnapshot>,
        query: CompiledQuery,
        base_sorted: Arc<Vec<u32>>,
        base_stats: ProjectionStats,
        show_hidden: bool,
        show_protected_system: bool,
        sort: SortSpec,
    ) {
        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut map) = self.active_proj_cancels.lock()
            && let Some(prev) = map.insert(tab_id, Arc::clone(&cancel))
        {
            prev.store(true, Ordering::Release);
        }
        let _ = self.proj_slot.push_collapse(
            ProjectionTask {
                tab_id,
                nav_gen,
                view_rev,
                snapshot,
                query,
                show_hidden,
                show_protected_system,
                sort,
                folder_sizes: None,
                type_names: None,
                cached_base_sorted: Some((base_sorted, base_stats)),
                cancel,
            },
            |existing| existing.tab_id == tab_id,
        );
    }

    pub fn request_icon_type(&self, ext_key: &str, is_dir: bool, dpi: u32) {
        let query_path = if is_dir {
            "folder".to_string()
        } else if ext_key.is_empty() {
            "file".to_string()
        } else {
            format!("file{ext_key}")
        };
        self.enqueue_icon_request(IconRequest {
            cache_key: ext_key.to_string(),
            query_path,
            use_file_attrs: true,
            is_dir,
            dpi,
            extra_large: false,
        });
    }

    pub fn request_icon_path(&self, cache_key: &str, real_path: &str, is_dir: bool, dpi: u32) {
        self.enqueue_icon_request(IconRequest {
            cache_key: cache_key.to_string(),
            query_path: real_path.to_string(),
            use_file_attrs: false,
            is_dir,
            dpi,
            extra_large: false,
        });
    }

    pub fn request_extra_large_icon_path(
        &self,
        cache_key: &str,
        real_path: &str,
        is_dir: bool,
        dpi: u32,
    ) {
        self.enqueue_icon_request(IconRequest {
            cache_key: cache_key.to_string(),
            query_path: real_path.to_string(),
            use_file_attrs: false,
            is_dir,
            dpi,
            extra_large: true,
        });
    }

    pub fn request_special_folder_icon(&self, cache_key: &str, special_token: &str, dpi: u32) {
        self.enqueue_icon_request(IconRequest {
            cache_key: cache_key.to_string(),
            query_path: format!("shell_known:{special_token}"),
            use_file_attrs: false,
            is_dir: true,
            dpi,
            extra_large: false,
        });
    }

    fn enqueue_icon_request(&self, req: IconRequest) {
        if let Ok(mut pending) = self.pending_icon_keys.lock() {
            let key = (req.cache_key.clone(), req.dpi);
            if pending.len() > 1024 || pending.contains_key(&key) {
                return;
            }
            pending.insert(key, true);
        }
        let match_key = req.cache_key.clone();
        let match_dpi = req.dpi;
        let evicted = self.icon_queue.push_collapse(req, |existing| {
            existing.cache_key == match_key && existing.dpi == match_dpi
        });
        if !evicted.is_empty()
            && let Ok(mut pending) = self.pending_icon_keys.lock()
        {
            for old in evicted {
                pending.remove(&(old.cache_key, old.dpi));
            }
        }
    }

    pub fn clear_pending_icon(&self, ext_key: &str, dpi: u32) {
        if let Ok(mut pending) = self.pending_icon_keys.lock() {
            pending.remove(&(ext_key.to_string(), dpi));
        }
    }

    /// Clear coalesced wake flag before draining on UI thread.
    pub fn take_wake(&self) {
        self.wake_pending.store(false, Ordering::Release);
    }

    pub fn try_recv(&self) -> Option<JobEvent> {
        self.ui_rx.try_recv().ok()
    }

    pub fn schedule_more_drain(&self) {
        wake_ui(&self.ui_hwnd, &self.wake_pending);
    }

    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        if let Ok(mut map) = self.active_read_cancels.lock() {
            for (_, f) in map.drain() {
                f.store(true, Ordering::Release);
            }
        }
        if let Ok(mut map) = self.active_proj_cancels.lock() {
            for (_, f) in map.drain() {
                f.store(true, Ordering::Release);
            }
        }
        if let Ok(mut map) = self.active_search_cancels.lock() {
            for (_, f) in map.drain() {
                f.store(true, Ordering::Release);
            }
        }
        self.path_probes.stop();
        if let Ok(mut map) = self.active_folder_size_cancels.lock() {
            for (_, (_, f)) in map.drain() {
                f.store(true, Ordering::Release);
            }
        }
        if let Ok(mut guard) = self.thumb_cancel.lock()
            && let Some((_, f)) = guard.take()
        {
            f.store(true, Ordering::Release);
        }
        if let Ok(mut guard) = self.shell_prop_cancel.lock()
            && let Some((_, f)) = guard.take()
        {
            f.store(true, Ordering::Release);
        }
        self.cancel_archive_preview();
        self.preview_slot.wake_all();
        self.read_abort.notify();
        self.local_slot.wake_all();
        self.virtual_queue.wake_all();
        self.remote_queue.wake_all();
        self.proj_slot.wake_all();
        self.search_slot.wake_all();
        self.icon_queue.wake_all();
        self.thumb_slot.wake_all();
        self.shell_prop_slot.wake_all();

        let deadline = Instant::now() + SHUTDOWN_WAIT;
        let all_exited = {
            let (lock, cv) = &*self.active_workers;
            let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
            while *count > 0 {
                while self.ui_rx.try_recv().is_ok() {}
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    break;
                }
                let wait_slice = rem.min(Duration::from_millis(20));
                let (ng, _) = cv
                    .wait_timeout(count, wait_slice)
                    .unwrap_or_else(|e| e.into_inner());
                count = ng;
            }
            *count == 0
        };
        while self.ui_rx.try_recv().is_ok() {}

        if let Ok(mut guard) = self.threads.lock() {
            if all_exited {
                for h in guard.drain(..) {
                    let _ = h.join();
                }
            } else {
                // Detach threads stuck in uninterruptible SMB/UNC kernel I/O.
                guard.clear();
            }
        }
    }
}

impl Drop for JobRuntime {
    fn drop(&mut self) {
        if !self.shutdown.load(Ordering::Acquire) {
            self.shutdown();
        }
    }
}

fn push_unique_path(list: &Mutex<Vec<WidePath>>, path: &WidePath) {
    if let Ok(mut g) = list.lock()
        && !g
            .iter()
            .any(|p| eq_ignore_ascii_case_u16(p.as_slice(), path.as_slice()))
    {
        g.push(path.clone());
    }
}

fn file_attributes(path: &WidePath) -> u32 {
    let ext = path.to_extended_wide_z();
    unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) }
}

fn send_cancellable(
    tx: &SyncSender<JobEvent>,
    ev: JobEvent,
    cancel: &AtomicBool,
    shutdown: &AtomicBool,
) -> bool {
    let mut current = ev;
    loop {
        if cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
            return false;
        }
        match tx.try_send(current) {
            Ok(()) => return true,
            Err(mpsc::TrySendError::Full(returned)) => {
                current = returned;
                if cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
                    return false;
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(mpsc::TrySendError::Disconnected(_)) => return false,
        }
    }
}

fn wake_ui(hwnd_raw: &AtomicU64, wake_pending: &AtomicBool) {
    if !wake_pending.swap(true, Ordering::AcqRel) {
        let h = hwnd_raw.load(Ordering::Acquire) as usize as *mut std::ffi::c_void;
        if !h.is_null() {
            unsafe {
                let _ = PostMessageW(Some(HWND(h)), WM_APP_WAKE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

fn execute_search_task(
    queued: &QueuedSearchTask,
    ev_client: &mut EverythingIpcClient,
    tx: &SyncSender<JobEvent>,
    hwnd_raw: &AtomicU64,
    wake_pending: &AtomicBool,
    shutdown: &AtomicBool,
) {
    let cancel = &queued.cancel;
    if cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
        return;
    }

    let task = &queued.task;
    let tab_id = task.tab_id;
    let nav_gen = task.nav_gen;
    let search_gen = task.search_gen;

    // Path A: Everything IPC index query (instant on indexed NTFS/ReFS volumes).
    if task.use_everything && task.everything_mode != EverythingMode::Disabled {
        let ev_mode = match task.query.mode() {
            SearchMatchMode::Literal => EverythingMatchMode::Literal,
            SearchMatchMode::Wildcard => EverythingMatchMode::Wildcard,
            SearchMatchMode::Regex => EverythingMatchMode::Regex,
        };
        let ev_query = EverythingQuery {
            root_dir: task.root_dir.clone(),
            pattern: task.query.raw_pattern().to_string(),
            mode: ev_mode,
            max_results: task.limits.max_entries.min(25_000),
            page_size: 2_000,
            show_hidden: task.show_hidden,
            show_protected_system: task.show_protected_system,
        };

        let mut emitted_started = false;
        let mut last_total_matches: Option<u32> = None;
        let mut send_aborted = false;

        let ev_res = ev_client.search_streaming(task.everything_mode, &ev_query, cancel, |batch| {
            if cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
                send_aborted = true;
                return false;
            }
            if !emitted_started {
                if !send_cancellable(
                    tx,
                    JobEvent::Search(SearchEvent::Started {
                        tab_id,
                        nav_gen,
                        search_gen,
                        backend: SearchBackend::Everything,
                    }),
                    cancel,
                    shutdown,
                ) {
                    send_aborted = true;
                    return false;
                }
                wake_ui(hwnd_raw, wake_pending);
                emitted_started = true;
            }
            last_total_matches = Some(batch.total_matches);
            let items: Vec<SearchResultEntry> = batch
                .items
                .into_iter()
                .map(|it| SearchResultEntry {
                    name: it.name,
                    rel_dir: it.rel_dir,
                    attrs: if it.attrs != 0 {
                        it.attrs
                    } else if it.is_dir {
                        FILE_ATTR_DIRECTORY
                    } else {
                        0
                    },
                    reparse_tag: 0,
                    size: it.size,
                    modified_ft: it.modified_ft,
                    created_ft: 0,
                    accessed_ft: 0,
                })
                .collect();
            let ok = send_cancellable(
                tx,
                JobEvent::Search(SearchEvent::Batch {
                    tab_id,
                    nav_gen,
                    search_gen,
                    backend: SearchBackend::Everything,
                    items,
                    total_matches: Some(batch.total_matches),
                    dirs_scanned: None,
                }),
                cancel,
                shutdown,
            );
            if ok {
                wake_ui(hwnd_raw, wake_pending);
            } else {
                send_aborted = true;
            }
            ok
        });

        if send_aborted || cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
            return;
        }

        match ev_res {
            Ok(summary) => {
                if !emitted_started
                    && !send_cancellable(
                        tx,
                        JobEvent::Search(SearchEvent::Started {
                            tab_id,
                            nav_gen,
                            search_gen,
                            backend: SearchBackend::Everything,
                        }),
                        cancel,
                        shutdown,
                    )
                {
                    return;
                }
                if send_cancellable(
                    tx,
                    JobEvent::Search(SearchEvent::End {
                        tab_id,
                        nav_gen,
                        search_gen,
                        backend: SearchBackend::Everything,
                        total_matches: Some(summary.total_matches),
                        truncated: summary.truncated,
                        dirs_scanned: None,
                        access_denied_dirs: 0,
                    }),
                    cancel,
                    shutdown,
                ) {
                    wake_ui(hwnd_raw, wake_pending);
                }
                return;
            }
            Err(EverythingIpcError::Cancelled) => return,
            Err(_) => {
                if emitted_started {
                    // Partial Everything results already streamed; finish cleanly without mixing backends.
                    if send_cancellable(
                        tx,
                        JobEvent::Search(SearchEvent::End {
                            tab_id,
                            nav_gen,
                            search_gen,
                            backend: SearchBackend::Everything,
                            total_matches: last_total_matches,
                            truncated: true,
                            dirs_scanned: None,
                            access_denied_dirs: 0,
                        }),
                        cancel,
                        shutdown,
                    ) {
                        wake_ui(hwnd_raw, wake_pending);
                    }
                    return;
                }
                // Otherwise fall through cleanly to Path B (recursive filesystem search).
            }
        }
    }

    if cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
        return;
    }

    // Path B: Iterative BFS recursive filesystem search fallback.
    if !send_cancellable(
        tx,
        JobEvent::Search(SearchEvent::Started {
            tab_id,
            nav_gen,
            search_gen,
            backend: SearchBackend::Filesystem,
        }),
        cancel,
        shutdown,
    ) {
        return;
    }
    wake_ui(hwnd_raw, wake_pending);

    let mut send_aborted = false;
    let fs_res = search_dir_recursive(
        &task.root_dir,
        |name, is_dir, size| task.query.matches_entry(name, is_dir, size),
        task.show_hidden,
        task.show_protected_system,
        task.limits,
        cancel,
        |batch| {
            if cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
                send_aborted = true;
                return false;
            }
            let items: Vec<SearchResultEntry> = batch
                .items
                .into_iter()
                .map(|it| SearchResultEntry {
                    name: it.name,
                    rel_dir: it.rel_dir,
                    attrs: it.attrs,
                    reparse_tag: it.reparse_tag,
                    size: it.size,
                    modified_ft: it.modified_ft,
                    created_ft: it.created_ft,
                    accessed_ft: it.accessed_ft,
                })
                .collect();
            let ok = send_cancellable(
                tx,
                JobEvent::Search(SearchEvent::Batch {
                    tab_id,
                    nav_gen,
                    search_gen,
                    backend: SearchBackend::Filesystem,
                    items,
                    total_matches: None,
                    dirs_scanned: Some(batch.dirs_scanned),
                }),
                cancel,
                shutdown,
            );
            if ok {
                wake_ui(hwnd_raw, wake_pending);
            } else {
                send_aborted = true;
            }
            ok
        },
    );

    if send_aborted || cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
        return;
    }

    match fs_res {
        Ok(summary) => {
            if send_cancellable(
                tx,
                JobEvent::Search(SearchEvent::End {
                    tab_id,
                    nav_gen,
                    search_gen,
                    backend: SearchBackend::Filesystem,
                    total_matches: None,
                    truncated: summary.truncated,
                    dirs_scanned: Some(summary.dirs_scanned),
                    access_denied_dirs: summary.access_denied_dirs,
                }),
                cancel,
                shutdown,
            ) {
                wake_ui(hwnd_raw, wake_pending);
            }
        }
        Err(message) => {
            if send_cancellable(
                tx,
                JobEvent::Search(SearchEvent::Error {
                    tab_id,
                    nav_gen,
                    search_gen,
                    message,
                }),
                cancel,
                shutdown,
            ) {
                wake_ui(hwnd_raw, wake_pending);
            }
        }
    }
}

/// A panic on one folder must not end the reader lane, nor leave the tab loading for ever.
fn read_or_report_panic(
    task: &ReadTask,
    tx: &SyncSender<JobEvent>,
    hwnd_raw: &AtomicU64,
    wake_pending: &AtomicBool,
    shutdown: &AtomicBool,
    metrics: Option<&MetricsSink>,
) {
    let done = crash::catch(|| {
        #[cfg(test)]
        panic_if_test_tab(task.tab_id);
        execute_read_task(task, tx, hwnd_raw, wake_pending, shutdown, metrics);
    });
    if done.is_none()
        && send_cancellable(
            tx,
            JobEvent::Read(ReadEvent::Failure {
                tab_id: task.tab_id,
                nav_gen: task.nav_gen,
                title: "Unable to show this location".to_string(),
                detail: "An unexpected error occurred while reading it.".to_string(),
            }),
            &task.cancel,
            shutdown,
        )
    {
        wake_ui(hwnd_raw, wake_pending);
    }
}

fn execute_read_task(
    task: &ReadTask,
    tx: &SyncSender<JobEvent>,
    hwnd_raw: &AtomicU64,
    wake_pending: &AtomicBool,
    shutdown: &AtomicBool,
    metrics: Option<&MetricsSink>,
) {
    if task.cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
        return;
    }

    if let Some(ref mode) = task.fake_mode {
        let (ftx, frx) = mpsc::sync_channel::<ReadEvent>(8);
        let cancel = Arc::clone(&task.cancel);
        let mode_c = mode.clone();
        let tid = task.tab_id;
        let nav_gen = task.nav_gen;
        let h = thread::spawn(move || {
            run_fake_enumeration(tid, nav_gen, &mode_c, &cancel, &ftx);
        });
        forward_read_events(
            frx,
            &task.cancel,
            shutdown,
            tx,
            hwnd_raw,
            wake_pending,
            metrics,
        );
        if !task.cancel.load(Ordering::Acquire) && !shutdown.load(Ordering::Acquire) {
            let _ = h.join();
        }
        return;
    }

    match &task.location {
        Location::ThisPc => {
            let drives = enumerate_drives();
            if task.cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
                return;
            }
            if !send_cancellable(
                tx,
                JobEvent::DrivesLoaded(drives.clone()),
                &task.cancel,
                shutdown,
            ) {
                return;
            }
            let batch = drives_to_raw_batch(&drives);
            let total_raw = batch.entries.len();
            if !send_cancellable(
                tx,
                JobEvent::Read(ReadEvent::Batch {
                    tab_id: task.tab_id,
                    nav_gen: task.nav_gen,
                    batch,
                }),
                &task.cancel,
                shutdown,
            ) {
                return;
            }
            if send_cancellable(
                tx,
                JobEvent::Read(ReadEvent::End {
                    tab_id: task.tab_id,
                    nav_gen: task.nav_gen,
                    total_raw,
                }),
                &task.cancel,
                shutdown,
            ) {
                wake_ui(hwnd_raw, wake_pending);
            }
        }
        Location::RecycleBin => {
            let tab_id = task.tab_id;
            let nav_gen = task.nav_gen;
            match enumerate_recycle_bin_streaming(&task.cancel, |batch| {
                if task.cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
                    return false;
                }
                let sent = send_cancellable(
                    tx,
                    JobEvent::Read(ReadEvent::Batch {
                        tab_id,
                        nav_gen,
                        batch,
                    }),
                    &task.cancel,
                    shutdown,
                );
                if sent {
                    wake_ui(hwnd_raw, wake_pending);
                }
                sent
            }) {
                Ok(total_raw) => {
                    if task.cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
                        return;
                    }
                    if send_cancellable(
                        tx,
                        JobEvent::Read(ReadEvent::End {
                            tab_id,
                            nav_gen,
                            total_raw,
                        }),
                        &task.cancel,
                        shutdown,
                    ) {
                        wake_ui(hwnd_raw, wake_pending);
                    }
                }
                Err(detail) => {
                    if send_cancellable(
                        tx,
                        JobEvent::Read(ReadEvent::Failure {
                            tab_id,
                            nav_gen,
                            title: "Recycle Bin unavailable".to_string(),
                            detail,
                        }),
                        &task.cancel,
                        shutdown,
                    ) {
                        wake_ui(hwnd_raw, wake_pending);
                    }
                }
            }
        }
        Location::Archive { archive, inner } => {
            match crate::fs::archive::enumerate_archive_dir(archive, inner, &task.cancel) {
                Ok(batch) => {
                    if task.cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
                        return;
                    }
                    let total_raw = batch.entries.len();
                    if total_raw > 0
                        && !send_cancellable(
                            tx,
                            JobEvent::Read(ReadEvent::Batch {
                                tab_id: task.tab_id,
                                nav_gen: task.nav_gen,
                                batch,
                            }),
                            &task.cancel,
                            shutdown,
                        )
                    {
                        return;
                    }
                    if send_cancellable(
                        tx,
                        JobEvent::Read(ReadEvent::End {
                            tab_id: task.tab_id,
                            nav_gen: task.nav_gen,
                            total_raw,
                        }),
                        &task.cancel,
                        shutdown,
                    ) {
                        wake_ui(hwnd_raw, wake_pending);
                    }
                }
                Err(detail) => {
                    if send_cancellable(
                        tx,
                        JobEvent::Read(ReadEvent::Failure {
                            tab_id: task.tab_id,
                            nav_gen: task.nav_gen,
                            title: "Archive unavailable".to_string(),
                            detail,
                        }),
                        &task.cancel,
                        shutdown,
                    ) {
                        wake_ui(hwnd_raw, wake_pending);
                    }
                }
            }
        }
        Location::FsPath(wp) => {
            if wp.is_unc_server_root() {
                match enumerate_unc_server_shares(wp, false) {
                    Ok(shares) => {
                        if task.cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
                            return;
                        }
                        let batch = unc_shares_to_raw_batch(&shares);
                        let total_raw = batch.entries.len();
                        if total_raw > 0
                            && !send_cancellable(
                                tx,
                                JobEvent::Read(ReadEvent::Batch {
                                    tab_id: task.tab_id,
                                    nav_gen: task.nav_gen,
                                    batch,
                                }),
                                &task.cancel,
                                shutdown,
                            )
                        {
                            return;
                        }
                        if send_cancellable(
                            tx,
                            JobEvent::Read(ReadEvent::End {
                                tab_id: task.tab_id,
                                nav_gen: task.nav_gen,
                                total_raw,
                            }),
                            &task.cancel,
                            shutdown,
                        ) {
                            wake_ui(hwnd_raw, wake_pending);
                        }
                    }
                    Err(detail) => {
                        if send_cancellable(
                            tx,
                            JobEvent::Read(ReadEvent::Failure {
                                tab_id: task.tab_id,
                                nav_gen: task.nav_gen,
                                title: "Network server unavailable".to_string(),
                                detail,
                            }),
                            &task.cancel,
                            shutdown,
                        ) {
                            wake_ui(hwnd_raw, wake_pending);
                        }
                    }
                }
            } else {
                enumerate_directory_streaming_cb(
                    task.tab_id,
                    task.nav_gen,
                    wp,
                    &task.cancel,
                    |ev| {
                        let ok = send_cancellable(tx, JobEvent::Read(ev), &task.cancel, shutdown);
                        if ok {
                            if let Some(m) = metrics {
                                m.record_queue_depth(1);
                            }
                            wake_ui(hwnd_raw, wake_pending);
                        }
                        ok
                    },
                );
            }
        }
    }
}

fn forward_read_events(
    rx: Receiver<ReadEvent>,
    cancel: &AtomicBool,
    shutdown: &AtomicBool,
    tx: &SyncSender<JobEvent>,
    hwnd_raw: &AtomicU64,
    wake_pending: &AtomicBool,
    metrics: Option<&MetricsSink>,
) {
    for ev in rx {
        if cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
            break;
        }
        if !send_cancellable(tx, JobEvent::Read(ev), cancel, shutdown) {
            break;
        }
        if let Some(m) = metrics {
            m.record_queue_depth(1);
        }
        wake_ui(hwnd_raw, wake_pending);
    }
}

fn enumerate_directory_streaming_cb(
    tab_id: u64,
    nav_gen: u64,
    dir: &WidePath,
    cancel: &Arc<AtomicBool>,
    mut emit: impl FnMut(ReadEvent) -> bool,
) {
    crate::fs::enum_dir::enumerate_directory_with_sink(tab_id, nav_gen, dir, cancel, &mut emit);
}

fn unc_shares_to_raw_batch(shares: &[String]) -> RawBatch {
    let mut name_arena = Vec::new();
    let mut entries = Vec::with_capacity(shares.len());
    for share in shares {
        let name_u16: Vec<u16> = share.encode_utf16().collect();
        let (Ok(off), Ok(len)) = (
            u32::try_from(name_arena.len()),
            u16::try_from(name_u16.len()),
        ) else {
            continue;
        };
        if len == 0 {
            continue;
        }
        name_arena.extend_from_slice(&name_u16);
        entries.push(EntryRecord {
            name_offset: off,
            name_len: len,
            ext_offset: compute_ext_offset(&name_u16, true),
            attrs: FILE_ATTR_DIRECTORY,
            reparse_tag: 0,
            size: 0,
            modified_ft: 0,
        });
    }
    RawBatch {
        name_arena,
        entries,
        created_ft: Vec::new(),
        accessed_ft: Vec::new(),
        recycle_meta: None,
    }
}

struct DirFindGuard(HANDLE);
impl Drop for DirFindGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = FindClose(self.0);
            }
        }
    }
}

fn measure_dir_bytes_no_surrogate(
    root: &WidePath,
    cancel: &AtomicBool,
    shutdown: &AtomicBool,
) -> Option<u64> {
    let mut total: u64 = 0;
    let mut stack: Vec<WidePath> = Vec::with_capacity(64);
    // Skip root itself if it is a name-surrogate reparse point (junction/symlink)
    {
        let ext = root.to_extended_wide_z();
        let mut find = WIN32_FIND_DATAW::default();
        if let Ok(h) = unsafe {
            FindFirstFileExW(
                PCWSTR(ext.as_ptr()),
                FindExInfoBasic,
                &mut find as *mut _ as *mut _,
                FindExSearchNameMatch,
                None,
                FIND_FIRST_EX_LARGE_FETCH,
            )
        } && !h.is_invalid()
        {
            let _fg = DirFindGuard(h);
            if (find.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
                && is_name_surrogate_reparse(find.dwReserved0)
            {
                return Some(0);
            }
        }
    }
    stack.push(root.clone());
    let star = [b'*' as u16];
    let mut dirs_visited = 0usize;
    const MAX_DIRS: usize = 250_000;

    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
            return None;
        }
        dirs_visited += 1;
        if dirs_visited > MAX_DIRS {
            break;
        }
        let pat = dir.join_child(&star).to_extended_wide_z();
        let mut find = WIN32_FIND_DATAW::default();
        let Ok(h) = (unsafe {
            FindFirstFileExW(
                PCWSTR(pat.as_ptr()),
                FindExInfoBasic,
                &mut find as *mut _ as *mut _,
                FindExSearchNameMatch,
                None,
                FIND_FIRST_EX_LARGE_FETCH,
            )
        }) else {
            continue;
        };
        if h.is_invalid() {
            continue;
        }
        let _fg = DirFindGuard(h);
        loop {
            if cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
                return None;
            }
            let len = find
                .cFileName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(find.cFileName.len());
            let name = &find.cFileName[..len];
            let is_dot = (len == 1 && name[0] == b'.' as u16)
                || (len == 2 && name[0] == b'.' as u16 && name[1] == b'.' as u16);
            if !is_dot && len > 0 {
                let is_dir = (find.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                let is_surrogate = (find.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
                    && is_name_surrogate_reparse(find.dwReserved0);
                if is_dir {
                    if !is_surrogate && dirs_visited.saturating_add(stack.len()) < MAX_DIRS {
                        stack.push(dir.join_child(name));
                    }
                } else {
                    let sz = ((find.nFileSizeHigh as u64) << 32) | (find.nFileSizeLow as u64);
                    total = total.saturating_add(sz);
                }
            }
            if unsafe { FindNextFileW(h, &mut find) }.is_err() {
                break;
            }
        }
    }
    Some(total)
}

fn default_type_name(is_dir: bool) -> String {
    if is_dir { "File folder" } else { "File" }.to_string()
}

fn resolve_type_and_icon_off_thread(req: &IconRequest) -> IconTypeInfo {
    let mut sfi = SHFILEINFOW::default();
    let wide: Vec<u16> = req.query_path.encode_utf16().chain(Some(0)).collect();
    let size_flag = if req.extra_large || req.dpi >= 144 {
        SHGFI_LARGEICON
    } else {
        SHGFI_SMALLICON
    };
    let fallback_attrs = if req.is_dir {
        FILE_ATTRIBUTE_DIRECTORY.0
    } else {
        FILE_ATTRIBUTE_NORMAL.0
    };

    if let Some(special) = req.query_path.strip_prefix("shell_known:") {
        let guid = match special {
            "this_pc" => Some(&FOLDERID_ComputerFolder),
            "recycle_bin" => Some(&FOLDERID_RecycleBinFolder),
            _ => None,
        };
        if let Some(fid) = guid
            && let Ok(pidl) = unsafe { SHGetKnownFolderIDList(fid, KF_FLAG_DEFAULT.0 as u32, None) }
        {
            let mut sfi = SHFILEINFOW::default();
            let res = unsafe {
                SHGetFileInfoW(
                    PCWSTR(pidl as *const u16),
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    Some(&mut sfi),
                    std::mem::size_of::<SHFILEINFOW>() as u32,
                    SHGFI_PIDL | SHGFI_ICON | size_flag | SHGFI_TYPENAME,
                )
            };
            unsafe {
                CoTaskMemFree(Some(pidl as *const _));
            }
            if res != 0 && !sfi.hIcon.0.is_null() {
                let len = sfi
                    .szTypeName
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(sfi.szTypeName.len());
                let type_name = String::from_utf16_lossy(&sfi.szTypeName[..len]);
                return IconTypeInfo {
                    ext_key: req.cache_key.clone(),
                    type_name,
                    icon: sfi.hIcon.0 as isize,
                    dpi: req.dpi,
                };
            }
        }
    }

    let mut res = 0usize;
    if req.extra_large {
        let idx_res = unsafe {
            SHGetFileInfoW(
                PCWSTR(wide.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(0),
                Some(&mut sfi),
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_SYSICONINDEX | SHGFI_TYPENAME,
            )
        };
        if idx_res != 0
            && let Ok(il) = unsafe { SHGetImageList::<IImageList>(SHIL_EXTRALARGE as i32) }
            && let Ok(hicon) = unsafe { il.GetIcon(sfi.iIcon, ILD_TRANSPARENT.0) }
            && !hicon.0.is_null()
        {
            sfi.hIcon = hicon;
            res = idx_res;
        }
    }

    if (res == 0 || sfi.hIcon.0.is_null()) && !req.use_file_attrs {
        sfi = SHFILEINFOW::default();
        res = unsafe {
            SHGetFileInfoW(
                PCWSTR(wide.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(0),
                Some(&mut sfi),
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | size_flag | SHGFI_TYPENAME,
            )
        };
    }

    if res == 0 || sfi.hIcon.0.is_null() {
        sfi = SHFILEINFOW::default();
        res = unsafe {
            SHGetFileInfoW(
                PCWSTR(wide.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(fallback_attrs),
                Some(&mut sfi),
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_USEFILEATTRIBUTES | SHGFI_TYPENAME | SHGFI_ICON | size_flag,
            )
        };
    }

    let type_name = if res != 0 {
        let len = sfi
            .szTypeName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(sfi.szTypeName.len());
        String::from_utf16_lossy(&sfi.szTypeName[..len])
    } else {
        default_type_name(req.is_dir)
    };
    IconTypeInfo {
        ext_key: req.cache_key.clone(),
        type_name,
        icon: sfi.hIcon.0 as isize,
        dpi: req.dpi,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sticky_watcher_queues_survive_full_ui_channel_and_dedup() {
        let rt = JobRuntime::start(HWND(std::ptr::null_mut()), None);

        // Fill the 256-slot ui_tx channel completely
        let p_fill = WidePath::from_str_lossless(r"C:\Fill");
        for _ in 0..256 {
            rt.ui_tx
                .try_send(JobEvent::WatcherDirty {
                    path: p_fill.clone(),
                })
                .expect("channel should accept 256 events");
        }
        assert!(
            rt.ui_tx
                .try_send(JobEvent::WatcherDirty { path: p_fill })
                .is_err()
        );

        let dir = std::env::temp_dir().join(format!(
            "lc-job-sticky-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let wp = WidePath::from_os_str(dir.as_os_str());

        let mut watcher = rt.start_watcher(wp.clone()).expect("start watcher");
        assert!(watcher.wait_armed(Duration::from_millis(1000)));
        // Trigger file creation inside watched directory (coalesce is 150ms)
        std::fs::write(dir.join("one.txt"), b"1").unwrap();
        std::fs::write(dir.join("two.txt"), b"2").unwrap();

        let deadline = Instant::now() + Duration::from_millis(1000);
        let mut drained = Vec::new();
        while Instant::now() < deadline {
            drained = rt.drain_watcher_dirty();
            if !drained.is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(drained, vec![wp.clone()]);

        // Verify sticky_unavailable_paths dedup and drain directly via helper
        push_unique_path(
            &rt.sticky_unavailable_paths,
            &WidePath::from_str_lossless(r"C:\Gone"),
        );
        push_unique_path(
            &rt.sticky_unavailable_paths,
            &WidePath::from_str_lossless(r"c:\gone"),
        );
        let unavail = rt.drain_watcher_unavailable();
        assert_eq!(unavail.len(), 1);
        assert!(rt.drain_watcher_unavailable().is_empty());

        watcher.stop();
        rt.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_worker_survives_a_panic_and_answers_the_request() {
        let dir = std::env::temp_dir().join(format!(
            "lc-job-panic-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), b"a").unwrap();
        let wp = WidePath::from_os_str(dir.as_os_str());
        let file = WidePath::from_os_str(dir.join("a.txt").as_os_str());
        let key = PROPERTYKEY::default();

        let rt = JobRuntime::start(HWND(std::ptr::null_mut()), None);
        let next = |what: &str| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if let Some(ev) = rt.try_recv() {
                    return ev;
                }
                thread::sleep(Duration::from_millis(2));
            }
            panic!("no answer from the worker: {what}");
        };
        // First the request that panics, then a normal one on the same worker.
        for tab_id in [PANIC_TAB, 1] {
            let panics = tab_id == PANIC_TAB;

            for (location, fake) in [
                (Location::FsPath(wp.clone()), None),
                (Location::RecycleBin, None),
                (Location::FsPath(wp.clone()), Some(FakeMode::Denied)),
            ] {
                // More often than any lane has threads.
                for _ in 0..if panics { 3 } else { 0 } {
                    rt.request_read(tab_id, 5, location.clone(), fake.clone());
                    let ev = next("read");
                    assert!(
                        matches!(
                            &ev,
                            JobEvent::Read(ReadEvent::Failure { tab_id: PANIC_TAB, nav_gen: 5, title, .. })
                                if title == "Unable to show this location"
                        ),
                        "{ev:?}"
                    );
                }
            }
            if !panics {
                rt.request_read(tab_id, 5, Location::FsPath(wp.clone()), None);
                loop {
                    match next("read") {
                        JobEvent::Read(ReadEvent::Batch { .. }) => {}
                        JobEvent::Read(ReadEvent::End { total_raw: 1, .. }) => break,
                        ev => panic!("{ev:?}"),
                    }
                }
                rt.request_read(
                    tab_id,
                    5,
                    Location::FsPath(wp.clone()),
                    Some(FakeMode::Denied),
                );
                let ev = next("remote read");
                assert!(
                    matches!(ev, JobEvent::Read(ReadEvent::Failure { .. })),
                    "{ev:?}"
                );
            }

            rt.request_projection(
                tab_id,
                5,
                6,
                Arc::new(DirSnapshot::new(Arc::new(wp.clone()))),
                CompiledQuery::empty(),
                false,
                false,
                SortSpec::default(),
            );
            match next("projection") {
                JobEvent::ProjectionFailed {
                    tab_id: PANIC_TAB,
                    nav_gen: 5,
                    view_rev: 6,
                } if panics => {}
                JobEvent::Projection(_) if !panics => {}
                ev => panic!("{ev:?}"),
            }

            rt.request_search(SearchTask {
                tab_id,
                nav_gen: 5,
                search_gen: 7,
                root_dir: wp.clone(),
                query: CompiledQuery::compile("a", false).unwrap(),
                show_hidden: false,
                show_protected_system: false,
                use_everything: false,
                everything_mode: EverythingMode::Disabled,
                limits: StorageLimits::default(),
            });
            loop {
                match next("search") {
                    JobEvent::Search(SearchEvent::Error { search_gen: 7, .. }) if panics => break,
                    JobEvent::Search(SearchEvent::End { .. }) if !panics => break,
                    JobEvent::Search(_) if !panics => {}
                    ev => panic!("{ev:?}"),
                }
            }

            rt.request_icon_type(if panics { "test:panic" } else { ".txt" }, false, 96);
            match next("icon") {
                JobEvent::IconResolved(info) if panics => {
                    assert_eq!((info.icon, info.type_name.as_str()), (0, "File"));
                }
                JobEvent::IconResolved(info) => assert_eq!(info.ext_key, ".txt"),
                ev => panic!("{ev:?}"),
            }

            // Every item of the batch is answered, not only the first one.
            let items = |n: usize| (0..n).map(|i| (format!("k{i}"), file.clone(), false));
            rt.request_thumbnails(tab_id, 5, items(3).collect());
            for i in 0..3 {
                match next("thumbnail") {
                    JobEvent::ThumbnailReady { key, pixels, .. } => {
                        assert_eq!(key, format!("k{i}"));
                        assert!(!panics || pixels.is_none());
                    }
                    ev => panic!("{ev:?}"),
                }
            }

            rt.request_shell_props(tab_id, 5, vec![("P".into(), key)], items(3).collect());
            match next("properties") {
                JobEvent::ShellPropsReady { items, .. } => {
                    assert_eq!(items.len(), 3);
                    assert_eq!(items[2].1, [("P".to_string(), String::new())]);
                }
                ev => panic!("{ev:?}"),
            }
        }
        rt.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn send_cancellable_exits_promptly_on_cancel_or_shutdown() {
        let (tx, _rx) = mpsc::sync_channel::<JobEvent>(1);
        let wp = WidePath::from_str_lossless(r"C:\A");
        tx.try_send(JobEvent::WatcherDirty { path: wp.clone() })
            .unwrap();

        // Cancel stops blocked send
        let cancel = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));
        let c2 = Arc::clone(&cancel);
        let h = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            c2.store(true, Ordering::Release);
        });
        let t0 = Instant::now();
        let ok = send_cancellable(
            &tx,
            JobEvent::WatcherDirty { path: wp.clone() },
            &cancel,
            &shutdown,
        );
        assert!(!ok);
        assert!(t0.elapsed() < Duration::from_millis(200));
        let _ = h.join();

        // Shutdown stops blocked send
        let cancel2 = Arc::new(AtomicBool::new(false));
        let shutdown2 = Arc::new(AtomicBool::new(false));
        let s2 = Arc::clone(&shutdown2);
        let h2 = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            s2.store(true, Ordering::Release);
        });
        let t1 = Instant::now();
        let ok2 = send_cancellable(
            &tx,
            JobEvent::WatcherDirty { path: wp },
            &cancel2,
            &shutdown2,
        );
        assert!(!ok2);
        assert!(t1.elapsed() < Duration::from_millis(200));
        let _ = h2.join();
    }

    #[test]
    fn address_probe_resolves_file_parent_and_respects_cancel() {
        let dir = std::env::temp_dir().join(format!(
            "lc-job-probe-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("target.txt");
        std::fs::write(&file_path, b"hi").unwrap();

        let dir_wp = WidePath::from_os_str(dir.as_os_str());
        let file_wp = WidePath::from_os_str(file_path.as_os_str());

        let rt = JobRuntime::start(HWND(std::ptr::null_mut()), None);

        // 1. File probe resolves to parent dir + reveal_key
        rt.request_address_probe(1, 10, file_wp.clone());
        let deadline = Instant::now() + Duration::from_millis(1000);
        let mut got = None;
        while Instant::now() < deadline {
            if let Some(res) = rt.pop_address_probe() {
                got = Some(res);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let res = got.expect("expected file address probe result");
        assert_eq!(res.tab_id, 1);
        assert_eq!(res.probe_gen, 10);
        assert_eq!(res.resolved_dir, dir_wp);
        assert_eq!(
            res.reveal_key,
            Some(EntryKey::from_slice(file_wp.file_name_u16()))
        );

        // 2. Directory probe resolves to itself + reveal_key == None
        rt.request_address_probe(2, 11, dir_wp.clone());
        let deadline2 = Instant::now() + Duration::from_millis(1000);
        let mut got2 = None;
        while Instant::now() < deadline2 {
            if let Some(res) = rt.pop_address_probe() {
                got2 = Some(res);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let res2 = got2.expect("expected dir address probe result");
        assert_eq!(res2.resolved_dir, dir_wp);
        assert_eq!(res2.reveal_key, None);

        // 3. Cancel removes queued/active probe results for tab
        rt.request_address_probe(3, 12, file_wp);
        rt.cancel_address_probe(3);
        thread::sleep(Duration::from_millis(30));
        rt.cancel_address_probe(3);
        assert!(rt.pop_address_probe().is_none());

        rt.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn link_probe_answers_folders_only_and_a_hung_one_does_not_delay_the_shutdown() {
        let dir = std::env::temp_dir().join(format!(
            "lc-job-link-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let folder = dir.join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(dir.join("a.txt"), b"hi").unwrap();
        let dir_wp = WidePath::from_os_str(dir.as_os_str());
        let link_to = |target: &std::path::Path| {
            let target = WidePath::from_os_str(target.as_os_str());
            crate::shell::file_ops::create_shortcut_lnk(&target, &dir_wp).unwrap()
        };
        let to_folder = link_to(&folder);
        let to_file = link_to(&dir.join("a.txt"));
        // Fails fast rather than hanging, as the server is this computer.
        let to_nowhere = link_to(std::path::Path::new(r"\\localhost\lc-no-such-share\x"));

        let rt = JobRuntime::start(HWND(std::ptr::null_mut()), None);
        for (probe_gen, link, is_folder) in [
            (1, &to_folder, true),
            (2, &to_file, false),
            (3, &to_nowhere, false),
        ] {
            rt.request_link_probe(1, probe_gen, link.clone());
            let deadline = Instant::now() + Duration::from_secs(20);
            let folder = loop {
                if let Some(JobEvent::LinkResolved {
                    probe_gen: answered,
                    folder,
                    ..
                }) = rt.try_recv()
                {
                    assert_eq!(answered, probe_gen);
                    break folder;
                }
                assert!(Instant::now() < deadline, "no answer for {link:?}");
                thread::sleep(Duration::from_millis(1));
            };
            assert_eq!(folder.is_some(), is_folder, "{link:?}");
        }

        let held = hold_lookups(&rt.path_probes(), &dir_wp);
        rt.request_link_probe(1, 4, to_folder);
        let started = Instant::now();
        rt.shutdown();
        assert!(started.elapsed() < SHUTDOWN_WAIT);
        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_preview_cancelled_before_it_starts_reads_nothing() {
        let root = unique_test_dir("preview-cancelled");
        let archive = root.join("a.zip");
        std::fs::write(&archive, b"x").unwrap();
        let archive = WidePath::from_os_str(archive.as_os_str());

        let base = root.join("base");
        let (tx, _rx) = mpsc::sync_channel(1);
        let worker = PreviewWorker {
            slot: Arc::new(LatestSlot::new()),
            temp: Arc::new(ArchiveTemp::new(base.clone())),
            current: Arc::new(CurrentRead::default()),
            tx,
            ui_hwnd: Arc::new(AtomicU64::new(0)),
            wake_pending: Arc::new(AtomicBool::new(false)),
            shutdown: Arc::new(AtomicBool::new(false)),
        };
        let task = |cancelled| PreviewTask {
            request: 1,
            tab_id: 1,
            archive: archive.clone(),
            inner_path: "a.txt".into(),
            password: None,
            cancel: Arc::new(AtomicBool::new(cancelled)),
        };
        worker.read_item(&task(true));
        assert!(!base.exists(), "it was started");
        worker.shutdown.store(true, Ordering::Release);
        worker.read_item(&task(false));
        assert!(!base.exists(), "it was started");
        worker.shutdown.store(false, Ordering::Release);
        worker.read_item(&task(false));
        assert!(base.exists(), "this shows that something was started");
        drop(worker);

        // Without a worker, the request stays where it waits.
        let rt = JobRuntime::start(HWND(std::ptr::null_mut()), None);
        rt.shutdown();
        assert!(rt.request_archive_preview(1, archive, "a.txt".into(), None));
        assert!(rt.preview_slot.state.lock().unwrap().is_some());
        assert!(rt.cancel_archive_preview());
        assert!(rt.preview_slot.state.lock().unwrap().is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_newer_archive_preview_stops_the_older_one_and_is_the_only_answer() {
        use std::io::Write;
        let root = std::env::temp_dir().join(format!(
            "lc-job-preview-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let archive = root.join("a.zip");
        let mut zw = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("big.bin", opts).unwrap();
        for _ in 0..200 {
            zw.write_all(&[0u8; 1024 * 1024]).unwrap();
        }
        for i in 0..30 {
            zw.start_file(format!("{i}.txt"), opts).unwrap();
            zw.write_all(i.to_string().as_bytes()).unwrap();
        }
        zw.finish().unwrap();
        let archive = WidePath::from_os_str(archive.as_os_str());

        let base = ArchiveTemp::default_base();
        let _ = std::fs::remove_dir_all(&base);
        let stage_files = || {
            let owners = std::fs::read_dir(&base).into_iter().flatten().flatten();
            owners
                .filter_map(|owner| std::fs::read_dir(owner.path().join("stage")).ok())
                .map(Iterator::count)
                .sum::<usize>()
        };
        let rt = JobRuntime::start(HWND(std::ptr::null_mut()), None);
        let ask = |name: &str| rt.request_archive_preview(1, archive.clone(), name.into(), None);
        assert!(ask("big.bin"));
        assert!(!ask("big.bin"), "it is being read already");
        let deadline = Instant::now() + Duration::from_secs(20);
        while stage_files() == 0 {
            assert!(Instant::now() < deadline, "the big item was not started");
            thread::sleep(Duration::from_millis(1));
        }
        for i in 0..30 {
            assert!(ask(&format!("{i}.txt")));
        }
        let mut answers = Vec::new();
        while answers.last().is_none_or(|name| name != "29.txt") {
            assert!(Instant::now() < deadline, "no answer: {answers:?}");
            if let Some(JobEvent::ArchiveTempExtracted {
                request,
                inner_paths,
                result,
                ..
            }) = rt.try_recv()
            {
                let is_last = inner_paths[0] == "29.txt";
                assert_eq!(rt.accept_archive_preview(request), is_last);
                if is_last {
                    let path = result.unwrap().remove(0);
                    assert_eq!(std::fs::read(path.to_os_string()).unwrap(), b"29");
                }
                answers.extend(inner_paths);
            }
            thread::sleep(Duration::from_millis(1));
        }
        assert!(!answers.contains(&"big.bin".to_string()));
        assert_eq!(stage_files(), 0, "the unfinished file is gone");

        // Nothing is left of an unfinished preview when the app closes.
        assert!(ask("big.bin"));
        while stage_files() == 0 {
            assert!(Instant::now() < deadline, "the big item was not started");
            thread::sleep(Duration::from_millis(1));
        }
        rt.shutdown();
        assert!(!base.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn shutdown_is_bounded_even_with_stuck_worker_and_full_channel() {
        let rt = JobRuntime::start(HWND(std::ptr::null_mut()), None);
        for _ in 0..256 {
            let _ = rt.ui_tx.try_send(JobEvent::WatcherDirty {
                path: WidePath::from_str_lossless(r"C:\Full"),
            });
        }

        // Simulate a worker thread stuck in uninterruptible kernel I/O for 1.5s
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let wg = WorkerGuard::enter(&rt.active_workers);
        thread::spawn(move || {
            let _wg = wg;
            let _ = release_rx.recv_timeout(Duration::from_millis(1500));
        });

        let t0 = Instant::now();
        rt.shutdown();
        let elapsed = t0.elapsed();
        assert!(
            elapsed >= Duration::from_millis(750) && elapsed < Duration::from_millis(1300),
            "expected bounded ~800ms shutdown, took {elapsed:?}"
        );
        let _ = release_tx.send(());
    }

    #[test]
    fn search_lane_streams_filesystem_matches_and_falls_back_cleanly() {
        let dir = std::env::temp_dir().join(format!(
            "lc-job-search-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        std::fs::create_dir_all(dir.join("sub").join("deep")).unwrap();
        std::fs::write(dir.join("root.txt"), b"a").unwrap();
        std::fs::write(dir.join("sub").join("match_a.txt"), b"bb").unwrap();
        std::fs::write(dir.join("sub").join("deep").join("match_b.txt"), b"ccc").unwrap();
        std::fs::write(dir.join("sub").join("ignore.log"), b"d").unwrap();

        let rt = JobRuntime::start(HWND(std::ptr::null_mut()), None);

        // 1. Direct filesystem search with wildcard query
        rt.request_search(SearchTask {
            tab_id: 7,
            nav_gen: 2,
            search_gen: 1,
            root_dir: WidePath::from_os_str(dir.as_os_str()),
            query: CompiledQuery::compile("*.txt", false).unwrap(),
            show_hidden: false,
            show_protected_system: false,
            use_everything: false,
            everything_mode: EverythingMode::Disabled,
            limits: StorageLimits::default(),
        });

        let deadline = Instant::now() + Duration::from_millis(2000);
        let mut saw_started = false;
        let mut saw_end = false;
        let mut names: Vec<(String, String)> = Vec::new();
        while Instant::now() < deadline && !saw_end {
            while let Some(ev) = rt.try_recv() {
                if let JobEvent::Search(sev) = ev {
                    match sev {
                        SearchEvent::Started {
                            tab_id,
                            nav_gen,
                            search_gen,
                            backend,
                        } => {
                            assert_eq!((tab_id, nav_gen, search_gen), (7, 2, 1));
                            assert_eq!(backend, SearchBackend::Filesystem);
                            saw_started = true;
                        }
                        SearchEvent::Batch {
                            backend,
                            items,
                            dirs_scanned,
                            ..
                        } => {
                            assert!(saw_started);
                            assert_eq!(backend, SearchBackend::Filesystem);
                            assert!(dirs_scanned.unwrap_or(0) >= 1);
                            for it in items {
                                names.push((
                                    String::from_utf16_lossy(&it.rel_dir),
                                    String::from_utf16_lossy(&it.name),
                                ));
                            }
                        }
                        SearchEvent::End {
                            backend,
                            truncated,
                            dirs_scanned,
                            access_denied_dirs,
                            ..
                        } => {
                            assert!(saw_started);
                            assert_eq!(backend, SearchBackend::Filesystem);
                            assert!(!truncated);
                            assert_eq!(dirs_scanned, Some(3));
                            assert_eq!(access_denied_dirs, 0);
                            saw_end = true;
                        }
                        SearchEvent::Error { message, .. } => {
                            panic!("unexpected search error: {message}");
                        }
                    }
                }
            }
            if !saw_end {
                thread::sleep(Duration::from_millis(10));
            }
        }
        assert!(saw_started && saw_end);
        names.sort();
        assert_eq!(
            names,
            vec![
                ("".to_string(), "root.txt".to_string()),
                ("sub".to_string(), "match_a.txt".to_string()),
                (r"sub\deep".to_string(), "match_b.txt".to_string()),
            ]
        );

        // 2. Fallback from Everything IPC to Filesystem on a nonexistent root yields SearchEvent::Error
        let missing = dir.join("does_not_exist");
        rt.request_search(SearchTask {
            tab_id: 7,
            nav_gen: 2,
            search_gen: 2,
            root_dir: WidePath::from_os_str(missing.as_os_str()),
            query: CompiledQuery::compile("foo", false).unwrap(),
            show_hidden: false,
            show_protected_system: false,
            use_everything: true,
            everything_mode: EverythingMode::Auto,
            limits: StorageLimits::default(),
        });

        let deadline2 = Instant::now() + Duration::from_millis(2000);
        let mut saw_fallback_start = false;
        let mut saw_error = false;
        while Instant::now() < deadline2 && !saw_error {
            while let Some(ev) = rt.try_recv() {
                if let JobEvent::Search(sev) = ev {
                    match sev {
                        SearchEvent::Started {
                            search_gen: 2,
                            backend,
                            ..
                        } => {
                            assert_eq!(backend, SearchBackend::Filesystem);
                            saw_fallback_start = true;
                        }
                        SearchEvent::Error { search_gen: 2, .. } => {
                            saw_error = true;
                        }
                        _ => {}
                    }
                }
            }
            if !saw_error {
                thread::sleep(Duration::from_millis(10));
            }
        }
        assert!(saw_fallback_start && saw_error);

        rt.cancel_search(7);
        rt.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drives_probe_state_coalesces_concurrent_requests_and_honors_forced_rerun() {
        let mut state = DrivesProbeState::default();
        assert!(state.begin(false));
        assert!(state.running);
        assert!(!state.rerun_requested);

        // Non-forced request while running coalesces without queuing another pass.
        assert!(!state.begin(false));
        assert!(!state.rerun_requested);

        // Forced request while running queues one rerun pass after completion.
        assert!(!state.begin(true));
        assert!(state.rerun_requested);

        assert!(state.finish_pass(false));
        assert!(state.running);
        assert!(!state.rerun_requested);

        // No further rerun queued: transitions back to idle.
        assert!(!state.finish_pass(false));
        assert!(!state.running);
        assert!(!state.rerun_requested);

        // Shutdown suppresses queued reruns and clears state.
        assert!(state.begin(false));
        assert!(!state.begin(true));
        assert!(!state.finish_pass(true));
        assert!(!state.running);
        assert!(!state.rerun_requested);
    }

    #[test]
    fn folder_sizes_job_sums_files_and_skips_junctions() {
        let base = std::env::temp_dir().join(format!(
            "lc-jobs-fsz-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let dir_a = base.join("FolderA");
        let sub_a = dir_a.join("Nested");
        let target = base.join("OutsideTarget");
        std::fs::create_dir_all(&sub_a).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(dir_a.join("one.bin"), vec![1u8; 100]).unwrap();
        std::fs::write(sub_a.join("two.bin"), vec![2u8; 250]).unwrap();
        std::fs::write(target.join("huge.bin"), vec![3u8; 10_000]).unwrap();

        let junc = dir_a.join("LinkOut");
        let mk = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junc.to_string_lossy(),
                &target.to_string_lossy(),
            ])
            .output()
            .unwrap();
        assert!(mk.status.success(), "mklink /J failed");

        let rt = JobRuntime::start(HWND(std::ptr::null_mut()), None);
        let base_wp = WidePath::from_os_str(base.as_os_str());
        let name_a: Vec<u16> = "FolderA".encode_utf16().collect();
        rt.request_folder_sizes(42, 3, base_wp, vec![name_a.clone()]);

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut computed = None;
        let mut saw_done = false;
        while Instant::now() < deadline && !saw_done {
            while let Some(ev) = rt.try_recv() {
                match ev {
                    JobEvent::FolderSizeComputed {
                        tab_id: 42,
                        nav_gen: 3,
                        key,
                        bytes,
                    } if key == EntryKey::from_slice(&name_a) => {
                        computed = Some(bytes);
                    }
                    JobEvent::FolderSizesDone {
                        tab_id: 42,
                        nav_gen: 3,
                    } => {
                        saw_done = true;
                    }
                    _ => {}
                }
            }
            if !saw_done {
                thread::sleep(Duration::from_millis(10));
            }
        }
        rt.shutdown();
        assert!(saw_done);
        assert_eq!(computed, Some(350));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn unc_shares_to_raw_batch_builds_directory_entries() {
        let shares = vec!["Public".to_string(), "Ubuntu".to_string()];
        let batch = unc_shares_to_raw_batch(&shares);
        assert_eq!(batch.entries.len(), 2);
        assert!(batch.entries[0].is_dir());
        assert!(batch.entries[1].is_dir());
    }

    #[test]
    fn folder_recovery_and_breadcrumb_children_support_more_than_40_siblings() {
        let base = std::env::temp_dir().join(format!(
            "lc-bl006-test-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        for i in 0..55 {
            std::fs::create_dir(base.join(format!("sub_{i:02}"))).unwrap();
        }
        let base_wp = WidePath::from_os_str(base.as_os_str());

        // Existing folder needs no recovery; missing nested folder recovers to nearest existing ancestor.
        assert!(JobRuntime::probe_folder_recovery_target(&base_wp).is_none());
        let missing = WidePath::from_os_str(base.join("gone").join("deep").as_os_str());
        assert_eq!(
            JobRuntime::probe_folder_recovery_target(&missing),
            Some(Location::FsPath(base_wp.clone()))
        );

        // Off-thread breadcrumb enumeration exposes >40 siblings.
        let rt = JobRuntime::start(HWND(std::ptr::null_mut()), None);
        let cancel = Arc::new(AtomicBool::new(false));
        rt.spawn_breadcrumb_children(
            7,
            base_wp,
            windows::Win32::Foundation::RECT::default(),
            false,
            false,
            cancel,
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut got_count = 0usize;
        while Instant::now() < deadline && got_count == 0 {
            while let Some(ev) = rt.try_recv() {
                if let JobEvent::BreadcrumbChildrenLoaded {
                    req_gen: 7,
                    children,
                    ..
                } = ev
                {
                    got_count = children.len();
                }
            }
            if got_count == 0 {
                thread::sleep(Duration::from_millis(10));
            }
        }
        rt.shutdown();
        assert_eq!(got_count, 55, "all 55 siblings (>40) must be returned");

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Collect read events until `want` tabs have ended or failed, in completion order.
    fn finished_reads(rt: &JobRuntime, want: usize, timeout: Duration) -> Vec<(u64, u64)> {
        let deadline = Instant::now() + timeout;
        let mut done = Vec::new();
        while done.len() < want && Instant::now() < deadline {
            match rt.try_recv() {
                Some(JobEvent::Read(
                    ReadEvent::End {
                        tab_id, nav_gen, ..
                    }
                    | ReadEvent::Failure {
                        tab_id, nav_gen, ..
                    },
                )) => done.push((tab_id, nav_gen)),
                Some(_) => {}
                None => thread::sleep(Duration::from_millis(5)),
            }
        }
        done
    }

    /// Leave no room for results, so any job that has one to deliver waits.
    fn fill_ui_channel(rt: &JobRuntime) {
        while rt
            .ui_tx
            .try_send(JobEvent::WatcherDirty {
                path: WidePath::from_str_lossless(r"C:\Fill"),
            })
            .is_ok()
        {}
    }

    /// Drain events until one matches `pred`.
    fn saw_event(rt: &JobRuntime, timeout: Duration, pred: impl Fn(&JobEvent) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            match rt.try_recv() {
                Some(ev) if pred(&ev) => return true,
                Some(_) => {}
                None => thread::sleep(Duration::from_millis(5)),
            }
        }
        false
    }

    fn wait_until_taken(queue: &BlockingQueue<ReadTask>) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !queue.queue.lock().unwrap().is_empty() {
            assert!(
                Instant::now() < deadline,
                "readers never took the queued jobs"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn unique_test_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lc-job-{tag}-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A `.tar` that opens but never delivers data: the reader blocks inside a real ReadFile call,
    /// as it does on a hung share. The path is not on a fixed drive, so it uses the remote lane.
    struct HungArchive {
        location: Location,
        server: std::os::windows::io::OwnedHandle,
    }

    impl HungArchive {
        fn new() -> Self {
            use std::os::windows::io::{FromRawHandle, OwnedHandle};
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn CreateNamedPipeW(
                    name: *const u16,
                    open_mode: u32,
                    pipe_mode: u32,
                    max_instances: u32,
                    out_buffer: u32,
                    in_buffer: u32,
                    default_timeout: u32,
                    security: *const std::ffi::c_void,
                ) -> *mut std::ffi::c_void;
            }
            const PIPE_ACCESS_OUTBOUND: u32 = 2;
            let name = format!(
                r"\\?\pipe\lc-job-hung-{}-{}.tar",
                std::process::id(),
                crate::metrics::qpc_now()
            );
            let name_z: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
            let raw = unsafe {
                CreateNamedPipeW(
                    name_z.as_ptr(),
                    PIPE_ACCESS_OUTBOUND,
                    0,
                    1,
                    4096,
                    4096,
                    0,
                    std::ptr::null(),
                )
            };
            assert!(!HANDLE(raw).is_invalid(), "create test pipe");
            Self {
                location: Location::Archive {
                    archive: WidePath::from_str_lossless(&name),
                    inner: String::new(),
                },
                server: unsafe { OwnedHandle::from_raw_handle(raw) },
            }
        }

        /// Block until the reader has opened the pipe, then let it enter ReadFile.
        fn wait_until_reading(&self) {
            use std::os::windows::io::AsRawHandle;
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn ConnectNamedPipe(
                    pipe: *mut std::ffi::c_void,
                    overlapped: *mut std::ffi::c_void,
                ) -> i32;
            }
            unsafe {
                ConnectNamedPipe(self.server.as_raw_handle(), std::ptr::null_mut());
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    #[test]
    fn closing_another_tab_keeps_thumbnails_and_closing_their_own_tab_stops_them() {
        let dir = unique_test_dir("thumbs");
        let rows = || {
            let missing = dir.join("missing.png");
            vec![(
                "k".to_string(),
                WidePath::from_os_str(missing.as_os_str()),
                false,
            )]
        };
        let is_thumb = |ev: &JobEvent| matches!(ev, JobEvent::ThumbnailReady { tab_id: 1, .. });
        let rt = JobRuntime::start(HWND(std::ptr::null_mut()), None);

        fill_ui_channel(&rt);
        rt.request_thumbnails(1, 1, rows());
        rt.cancel_tab(2);
        let kept = saw_event(&rt, Duration::from_secs(5), is_thumb);

        fill_ui_channel(&rt);
        rt.request_thumbnails(1, 2, rows());
        rt.cancel_tab(1);
        let stopped = !saw_event(&rt, Duration::from_millis(300), is_thumb);

        rt.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(kept, "closing tab 2 cancelled tab 1's thumbnails");
        assert!(stopped, "closing tab 1 left its thumbnails running");
    }

    #[test]
    fn refreshing_a_tab_keeps_its_folder_size_run() {
        let dir = unique_test_dir("sizes");
        std::fs::create_dir_all(dir.join("Sub")).unwrap();
        let sub: Vec<u16> = "Sub".encode_utf16().collect();
        let is_done = |ev: &JobEvent| matches!(ev, JobEvent::FolderSizesDone { tab_id: 1, .. });
        let rt = JobRuntime::start(HWND(std::ptr::null_mut()), None);

        fill_ui_channel(&rt);
        rt.request_folder_sizes(1, 7, WidePath::from_os_str(dir.as_os_str()), vec![sub]);
        // A refresh cancels the tab's read, but the folder being measured is the same.
        rt.cancel_tab(1);
        let finished = saw_event(&rt, Duration::from_secs(5), is_done);
        let accepted = rt.is_current_folder_size_run(1, 7);
        rt.cancel_folder_sizes(1);
        let accepted_after_leaving = rt.is_current_folder_size_run(1, 7);

        rt.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(finished, "refresh cancelled the folder size run");
        assert!(accepted);
        assert!(!accepted_after_leaving);
    }

    #[test]
    fn reads_are_routed_by_how_long_they_can_stall() {
        let system = std::env::var("SystemDrive").unwrap();
        let archive = |path: &str| Location::Archive {
            archive: WidePath::from_str_lossless(path),
            inner: String::new(),
        };
        let folder = |path: &str| Location::FsPath(WidePath::from_str_lossless(path));
        let lane = |loc: Location| read_lane(&loc, None);

        assert_eq!(lane(Location::ThisPc), ReadLane::Virtual);
        assert_eq!(lane(folder(&format!(r"{system}\Windows"))), ReadLane::Local);
        assert_eq!(lane(Location::RecycleBin), ReadLane::Virtual);
        assert_eq!(
            lane(archive(&format!(r"{system}\a.zip"))),
            ReadLane::Virtual
        );
        assert_eq!(lane(archive(r"\\server\share\a.zip")), ReadLane::Remote);
        assert_eq!(lane(folder(r"\\server\share")), ReadLane::Remote);
        assert_eq!(
            read_lane(&Location::ThisPc, Some(&FakeMode::Denied)),
            ReadLane::Remote
        );
    }

    #[test]
    fn only_reads_that_can_hang_are_aborted() {
        let rt = JobRuntime::start(HWND(std::ptr::null_mut()), None);
        let threads = rt.abortable_threads.clone();
        rt.shutdown();
        assert_eq!(
            threads,
            [
                "lc-remote-reader-0",
                "lc-remote-reader-1",
                "lc-arch-preview"
            ]
        );

        // The preview thread serves every kind of archive, so it decides for each one.
        let system = std::env::var("SystemDrive").unwrap();
        let current = CurrentRead::default();
        let cancel = Arc::new(AtomicBool::new(false));
        let registers = |path: &str| {
            let guard = begin_archive_read(&current, &WidePath::from_str_lossless(path), &cancel);
            let registered = current.0.lock().unwrap().is_some();
            assert_eq!(guard.is_some(), registered);
            registered
        };
        assert!(!registers(&format!(r"{system}\a.zip")));
        assert!(!registers(&format!(r"\\?\{system}\a.zip")));
        assert!(registers(r"\\server\share\a.zip"));
    }

    #[test]
    fn shutdown_does_not_wait_longer_for_a_reader_that_is_stuck() {
        let rt = JobRuntime::start(HWND(std::ptr::null_mut()), None);
        // Stands for a local reader blocked in a driver: a worker that never reports its end.
        let stuck = WorkerGuard::enter(&rt.active_workers);
        let t0 = Instant::now();
        rt.shutdown();
        let elapsed = t0.elapsed();
        drop(stuck);
        assert!(elapsed >= SHUTDOWN_WAIT, "it did not wait: {elapsed:?}");
        assert!(
            elapsed < SHUTDOWN_WAIT + Duration::from_millis(700),
            "shutdown took {elapsed:?}"
        );
    }

    #[test]
    fn aborting_a_cancelled_read_never_hits_the_next_read_on_the_same_thread() {
        use std::io::{Read, Write};
        let (mut rx_a, _tx_a) = std::io::pipe().unwrap();
        let (mut rx_b, mut tx_b) = std::io::pipe().unwrap();
        let cancel_a = Arc::new(AtomicBool::new(false));
        let cancel_b = Arc::new(AtomicBool::new(false));
        let current = Arc::new(CurrentRead::default());
        let (started_tx, started_rx) = mpsc::channel();

        let (cur, ca, cb) = (
            Arc::clone(&current),
            Arc::clone(&cancel_a),
            Arc::clone(&cancel_b),
        );
        let worker = thread::spawn(move || {
            let mut buf = [0u8; 1];
            let first = {
                let _g = cur.begin(&ca);
                started_tx.send(()).unwrap();
                rx_a.read(&mut buf).map_err(|e| e.raw_os_error())
            };
            let _g = cur.begin(&cb);
            started_tx.send(()).unwrap();
            let second = rx_b.read(&mut buf).map_err(|e| e.raw_os_error());
            (first, second)
        });
        let reader = ReaderThread {
            name: "test",
            thread: worker.as_handle().try_clone_to_owned().unwrap(),
            current,
        };

        started_rx.recv().unwrap();
        assert!(!reader.abort_cancelled_read(false), "not cancelled yet");
        cancel_a.store(true, Ordering::Release);
        // Keep aborting while the thread finishes read A, starts read B and blocks in it.
        let mut b_started_at = None;
        let deadline = Instant::now() + Duration::from_secs(5);
        while b_started_at.is_none_or(|t: Instant| t.elapsed() < Duration::from_millis(150)) {
            assert!(Instant::now() < deadline, "read A was never aborted");
            reader.abort_cancelled_read(false);
            if b_started_at.is_none() && started_rx.try_recv().is_ok() {
                b_started_at = Some(Instant::now());
            }
        }
        tx_b.write_all(b"b").unwrap();
        let (first, second) = worker.join().unwrap();
        const ERROR_OPERATION_ABORTED: i32 = 995;
        assert_eq!(first, Err(Some(ERROR_OPERATION_ABORTED)));
        assert_eq!(second, Ok(1));
    }

    #[test]
    fn hung_remote_reads_do_not_block_local_virtual_views() {
        let dir = unique_test_dir("virtual");
        let zip = dir.join("empty.zip");
        // Smallest valid ZIP: an end-of-central-directory record with no entries.
        let mut eocd = b"PK\x05\x06".to_vec();
        eocd.resize(22, 0);
        std::fs::write(&zip, eocd).unwrap();

        let rt = JobRuntime::start(HWND(std::ptr::null_mut()), None);
        for tab_id in [1, 2] {
            rt.request_read(
                tab_id,
                1,
                Location::FsPath(WidePath::from_str_lossless(r"C:\Fake")),
                Some(FakeMode::SlowMs(60_000)),
            );
        }
        wait_until_taken(&rt.remote_queue);
        rt.request_read(3, 1, Location::ThisPc, None);
        rt.request_read(
            4,
            1,
            Location::Archive {
                archive: WidePath::from_os_str(zip.as_os_str()),
                inner: String::new(),
            },
            None,
        );
        let mut done = finished_reads(&rt, 2, Duration::from_secs(5));
        done.sort_unstable();
        rt.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(done, vec![(3, 1), (4, 1)]);
    }

    #[test]
    fn stalled_virtual_views_do_not_block_local_folders() {
        let dir = unique_test_dir("stalled");
        let rt = JobRuntime::start(HWND(std::ptr::null_mut()), None);
        // Hold both virtual readers by leaving them no room to deliver their results.
        fill_ui_channel(&rt);
        for tab_id in [1, 2] {
            let archive = Location::Archive {
                archive: WidePath::from_os_str(dir.join("missing.zip").as_os_str()),
                inner: String::new(),
            };
            rt.request_read(tab_id, 1, archive, None);
        }
        wait_until_taken(&rt.virtual_queue);
        rt.request_read(3, 1, Location::ThisPc, None);
        let folder = Location::FsPath(WidePath::from_os_str(dir.as_os_str()));
        rt.request_read(4, 1, folder, None);
        wait_until_taken(&rt.local_slot);
        let waiting: Vec<u64> = {
            let queue = rt.virtual_queue.queue.lock().unwrap();
            queue.iter().map(|t| t.tab_id).collect()
        };
        rt.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(waiting, [3], "This PC waits for a virtual reader");
    }

    #[test]
    fn newest_local_read_is_served_first_and_coalesced_per_tab() {
        let dir = unique_test_dir("newest");
        let loc = Location::FsPath(WidePath::from_os_str(dir.as_os_str()));
        let rt = JobRuntime::start(HWND(std::ptr::null_mut()), None);
        // Hold the reader on tab 1 by leaving it no room to deliver its result.
        fill_ui_channel(&rt);
        rt.request_read(1, 1, loc.clone(), None);
        wait_until_taken(&rt.local_slot);
        rt.request_read(2, 1, loc.clone(), None);
        rt.request_read(3, 1, loc.clone(), None);
        rt.request_read(4, 1, loc.clone(), None);
        rt.request_read(2, 2, loc, None);
        let done = finished_reads(&rt, 4, Duration::from_secs(5));
        rt.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(done, vec![(1, 1), (2, 2), (4, 1), (3, 1)]);
    }

    #[test]
    fn cancelling_hung_reads_frees_their_workers_without_reporting_an_error() {
        let hung = [HungArchive::new(), HungArchive::new()];
        let rt = JobRuntime::start(HWND(std::ptr::null_mut()), None);
        for (tab_id, h) in (1..).zip(&hung) {
            rt.request_read(tab_id, 1, h.location.clone(), None);
        }
        for h in &hung {
            h.wait_until_reading();
        }
        // One read is cancelled by closing its tab, the other by navigating the tab elsewhere.
        rt.cancel_tab(1);
        rt.request_read(
            2,
            2,
            Location::FsPath(WidePath::from_str_lossless(r"C:\Fake")),
            Some(FakeMode::Denied),
        );
        rt.request_read(
            3,
            1,
            Location::FsPath(WidePath::from_str_lossless(r"C:\Fake")),
            Some(FakeMode::Denied),
        );
        let mut done = finished_reads(&rt, 2, Duration::from_secs(3));
        done.extend(finished_reads(&rt, 1, Duration::from_millis(200)));
        done.sort_unstable();
        // Dropping the pipe servers releases the readers even if the cancel did not work.
        drop(hung);
        rt.shutdown();
        assert_eq!(done, vec![(2, 2), (3, 1)]);
    }

    #[test]
    fn shutdown_aborts_a_hung_read_instead_of_waiting_for_the_deadline() {
        let hung = HungArchive::new();
        let rt = JobRuntime::start(HWND(std::ptr::null_mut()), None);
        rt.request_read(1, 1, hung.location.clone(), None);
        hung.wait_until_reading();
        let t0 = Instant::now();
        rt.shutdown();
        let elapsed = t0.elapsed();
        drop(hung);
        assert!(
            elapsed < Duration::from_millis(600),
            "shutdown took {elapsed:?}"
        );
    }
}
