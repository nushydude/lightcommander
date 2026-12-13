use crate::fs::drives::{
    DriveInfo, KnownFolderSeed, drives_to_raw_batch, enumerate_drives, is_likely_local_fixed,
    query_default_pinned_folders,
};
use crate::fs::enum_dir::ReadEvent;
use crate::fs::fake_provider::{FakeMode, run_fake_enumeration};
use crate::fs::tree_loader::{TREE_PAGE_SIZE, TreeChildrenResult, enumerate_tree_children};
use crate::fs::watcher::{DirWatcher, WatcherSink};
use crate::metrics::MetricsSink;
use crate::model::entry::{DirSnapshot, EntryKey};
use crate::model::filter::{ProjectionStats, build_projection};
use crate::model::location::{Location, WidePath, eq_ignore_ascii_case_u16};
use crate::model::sort::SortSpec;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::DeleteObject;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES, GetFileAttributesW,
    INVALID_FILE_ATTRIBUTES,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SMALLICON, SHGFI_TYPENAME,
    SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW,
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

#[derive(Clone, Debug)]
pub struct IconTypeInfo {
    pub ext_key: String,
    pub type_name: String,
    pub icon: isize, // HICON stored as isize for Send across threads; owned by IconCache
    pub dpi: u32,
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
pub enum JobEvent {
    Read(ReadEvent),
    Projection(ProjectionResult),
    KnownFolders(Vec<KnownFolderSeed>),
    DrivesLoaded(Vec<DriveInfo>),
    TreeChildren(TreeChildrenResult),
    IconResolved(IconTypeInfo),
    WatcherDirty { path: WidePath },
    WatcherUnavailable { path: WidePath },
}

#[derive(Clone)]
struct ReadTask {
    tab_id: u64,
    nav_gen: u64,
    location: Location,
    cancel: Arc<AtomicBool>,
    fake_mode: Option<FakeMode>,
}

#[derive(Clone)]
struct ProjectionTask {
    tab_id: u64,
    nav_gen: u64,
    view_rev: u64,
    snapshot: Arc<DirSnapshot>,
    filter_text: String,
    show_hidden: bool,
    sort: SortSpec,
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
    fn wake_all(&self) {
        self.cv.notify_all();
    }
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
    fn push_collapse(&self, item: T, pred: impl Fn(&T) -> bool) {
        if let Ok(mut g) = self.queue.lock() {
            g.retain(|existing| !pred(existing));
            while g.len() >= self.cap {
                g.pop_front();
            }
            g.push_back(item);
            self.cv.notify_one();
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

pub struct JobRuntime {
    shutdown: Arc<AtomicBool>,
    ui_hwnd: Arc<AtomicU64>,
    wake_pending: Arc<AtomicBool>,
    ui_rx: Receiver<JobEvent>,
    ui_tx: SyncSender<JobEvent>,
    local_slot: Arc<LatestSlot<ReadTask>>,
    remote_queue: Arc<BlockingQueue<ReadTask>>,
    proj_slot: Arc<LatestSlot<ProjectionTask>>,
    icon_queue: Arc<BlockingQueue<IconRequest>>,
    active_read_cancels: Mutex<HashMap<u64, Arc<AtomicBool>>>,
    active_proj_cancels: Mutex<HashMap<u64, Arc<AtomicBool>>>,
    active_probe_cancels: Mutex<HashMap<u64, Arc<AtomicBool>>>,
    probe_results: Arc<Mutex<VecDeque<AddressProbeResult>>>,
    sticky_dirty_paths: Arc<Mutex<Vec<WidePath>>>,
    sticky_unavailable_paths: Arc<Mutex<Vec<WidePath>>>,
    active_workers: Arc<(Mutex<usize>, Condvar)>,
    pending_icon_keys: Mutex<HashMap<(String, u32), bool>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl JobRuntime {
    pub fn start(hwnd: HWND, metrics: Option<Arc<MetricsSink>>) -> Rc<Self> {
        let shutdown = Arc::new(AtomicBool::new(false));
        let ui_hwnd = Arc::new(AtomicU64::new(hwnd.0 as usize as u64));
        let wake_pending = Arc::new(AtomicBool::new(false));
        let (ui_tx, ui_rx) = mpsc::sync_channel::<JobEvent>(256);

        let local_slot = Arc::new(LatestSlot::<ReadTask>::new());
        let remote_queue = Arc::new(BlockingQueue::<ReadTask>::new(16));
        let proj_slot = Arc::new(LatestSlot::<ProjectionTask>::new());
        let icon_queue = Arc::new(BlockingQueue::<IconRequest>::new(256));
        let active_workers = Arc::new((Mutex::new(0usize), Condvar::new()));

        let mut threads = Vec::new();

        // Lane 1: local foreground reader (1 thread)
        {
            let slot = Arc::clone(&local_slot);
            let sd = Arc::clone(&shutdown);
            let tx = ui_tx.clone();
            let hw = Arc::clone(&ui_hwnd);
            let wp = Arc::clone(&wake_pending);
            let met = metrics.clone();
            let wg = WorkerGuard::enter(&active_workers);
            threads.push(
                thread::Builder::new()
                    .name("lc-local-reader".into())
                    .spawn(move || {
                        let _wg = wg;
                        loop {
                            let task = {
                                let mut g = slot.state.lock().unwrap();
                                while g.is_none() && !sd.load(Ordering::Acquire) {
                                    g = slot.cv.wait(g).unwrap();
                                }
                                if sd.load(Ordering::Acquire) {
                                    return;
                                }
                                g.take()
                            };
                            if let Some(t) = task {
                                execute_read_task(&t, &tx, &hw, &wp, &sd, met.as_deref());
                            }
                        }
                    })
                    .expect("spawn local reader"),
            );
        }

        // Lane 2: potentially blocking / remote / slow reader (2 threads)
        for idx in 0..2 {
            let q = Arc::clone(&remote_queue);
            let sd = Arc::clone(&shutdown);
            let tx = ui_tx.clone();
            let hw = Arc::clone(&ui_hwnd);
            let wp = Arc::clone(&wake_pending);
            let met = metrics.clone();
            let wg = WorkerGuard::enter(&active_workers);
            threads.push(
                thread::Builder::new()
                    .name(format!("lc-remote-reader-{idx}"))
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
                                execute_read_task(&t, &tx, &hw, &wp, &sd, met.as_deref());
                            }
                        }
                    })
                    .expect("spawn remote reader"),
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
                                let mut g = slot.state.lock().unwrap();
                                while g.is_none() && !sd.load(Ordering::Acquire) {
                                    g = slot.cv.wait(g).unwrap();
                                }
                                if sd.load(Ordering::Acquire) {
                                    return;
                                }
                                g.take()
                            };
                            if let Some(t) = task {
                                if t.cancel.load(Ordering::Acquire) {
                                    continue;
                                }
                                let (ordered_indices, stats) = build_projection(
                                    &t.snapshot,
                                    &t.filter_text,
                                    t.show_hidden,
                                    t.sort,
                                );
                                if t.cancel.load(Ordering::Acquire) {
                                    continue;
                                }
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
                                }
                            }
                        }
                    })
                    .expect("spawn projection worker"),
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
                                let info = resolve_type_and_icon_off_thread(&req);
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

        Rc::new(Self {
            shutdown,
            ui_hwnd,
            wake_pending,
            ui_rx,
            ui_tx,
            local_slot,
            remote_queue,
            proj_slot,
            icon_queue,
            active_read_cancels: Mutex::new(HashMap::new()),
            active_proj_cancels: Mutex::new(HashMap::new()),
            active_probe_cancels: Mutex::new(HashMap::new()),
            probe_results: Arc::new(Mutex::new(VecDeque::new())),
            sticky_dirty_paths: Arc::new(Mutex::new(Vec::new())),
            sticky_unavailable_paths: Arc::new(Mutex::new(Vec::new())),
            active_workers,
            pending_icon_keys: Mutex::new(HashMap::new()),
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
        let tx = self.ui_tx.clone();
        let hw = Arc::clone(&self.ui_hwnd);
        let wp = Arc::clone(&self.wake_pending);
        let sd = Arc::clone(&self.shutdown);
        let wg = WorkerGuard::enter(&self.active_workers);
        let _ = thread::Builder::new()
            .name("lc-drives".into())
            .spawn(move || {
                let _wg = wg;
                let drives = enumerate_drives();
                let never_cancel = AtomicBool::new(false);
                if send_cancellable(&tx, JobEvent::DrivesLoaded(drives), &never_cancel, &sd) {
                    wake_ui(&hw, &wp);
                }
            });
    }

    pub fn spawn_tree_children(&self, node_id: u64, dir: WidePath, offset: usize) {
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
                if let Ok((children, has_more)) =
                    enumerate_tree_children(&dir, offset, TREE_PAGE_SIZE, &cancel)
                {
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

    pub fn request_address_probe(&self, tab_id: u64, probe_gen: u64, path: WidePath) {
        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut map) = self.active_probe_cancels.lock()
            && let Some(prev) = map.insert(tab_id, Arc::clone(&cancel))
        {
            prev.store(true, Ordering::Release);
        }

        let results = Arc::clone(&self.probe_results);
        let hw = Arc::clone(&self.ui_hwnd);
        let wp = Arc::clone(&self.wake_pending);
        let sd = Arc::clone(&self.shutdown);
        let wg = WorkerGuard::enter(&self.active_workers);
        let _ = thread::Builder::new()
            .name("lc-addr-probe".into())
            .spawn(move || {
                let _wg = wg;
                if cancel.load(Ordering::Acquire) || sd.load(Ordering::Acquire) {
                    return;
                }
                let ext = path.to_extended_wide_z();
                let attrs = unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) };
                if cancel.load(Ordering::Acquire) || sd.load(Ordering::Acquire) {
                    return;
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
            });
    }

    pub fn cancel_address_probe(&self, tab_id: u64) {
        if let Ok(mut map) = self.active_probe_cancels.lock()
            && let Some(flag) = map.remove(&tab_id)
        {
            flag.store(true, Ordering::Release);
        }
        if let Ok(mut q) = self.probe_results.lock() {
            q.retain(|r| r.tab_id != tab_id);
        }
    }

    pub fn pop_address_probe(&self) -> Option<AddressProbeResult> {
        self.probe_results.lock().ok()?.pop_front()
    }

    pub fn cancel_tab(&self, tab_id: u64) {
        if let Ok(mut map) = self.active_read_cancels.lock()
            && let Some(flag) = map.remove(&tab_id)
        {
            flag.store(true, Ordering::Release);
        }
        if let Ok(mut map) = self.active_proj_cancels.lock()
            && let Some(flag) = map.remove(&tab_id)
        {
            flag.store(true, Ordering::Release);
        }
        self.cancel_address_probe(tab_id);
        if let Ok(mut g) = self.local_slot.state.lock()
            && g.as_ref().is_some_and(|t| t.tab_id == tab_id)
        {
            *g = None;
        }
        if let Ok(mut g) = self.proj_slot.state.lock()
            && g.as_ref().is_some_and(|t| t.tab_id == tab_id)
        {
            *g = None;
        }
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
        }

        let is_local = match &location {
            Location::ThisPc => false,
            Location::FsPath(wp) => fake_mode.is_none() && is_likely_local_fixed(wp),
        };

        let task = ReadTask {
            tab_id,
            nav_gen,
            location,
            cancel,
            fake_mode,
        };
        if is_local {
            self.local_slot.replace(task);
        } else {
            self.remote_queue
                .push_collapse(task, |existing| existing.tab_id == tab_id);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn request_projection(
        &self,
        tab_id: u64,
        nav_gen: u64,
        view_rev: u64,
        snapshot: Arc<DirSnapshot>,
        filter_text: String,
        show_hidden: bool,
        sort: SortSpec,
    ) {
        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut map) = self.active_proj_cancels.lock()
            && let Some(prev) = map.insert(tab_id, Arc::clone(&cancel))
        {
            prev.store(true, Ordering::Release);
        }
        self.proj_slot.replace(ProjectionTask {
            tab_id,
            nav_gen,
            view_rev,
            snapshot,
            filter_text,
            show_hidden,
            sort,
            cancel,
        });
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
        });
    }

    pub fn request_icon_path(&self, cache_key: &str, real_path: &str, is_dir: bool, dpi: u32) {
        self.enqueue_icon_request(IconRequest {
            cache_key: cache_key.to_string(),
            query_path: real_path.to_string(),
            use_file_attrs: false,
            is_dir,
            dpi,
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
        self.icon_queue.push_collapse(req, |existing| {
            existing.cache_key == match_key && existing.dpi == match_dpi
        });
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
        if let Ok(mut map) = self.active_probe_cancels.lock() {
            for (_, f) in map.drain() {
                f.store(true, Ordering::Release);
            }
        }
        self.local_slot.wake_all();
        self.remote_queue.wake_all();
        self.proj_slot.wake_all();
        self.icon_queue.wake_all();

        let deadline = Instant::now() + Duration::from_millis(800);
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
        Location::FsPath(wp) => {
            enumerate_directory_streaming_cb(task.tab_id, task.nav_gen, wp, &task.cancel, |ev| {
                let ok = send_cancellable(tx, JobEvent::Read(ev), &task.cancel, shutdown);
                if ok {
                    if let Some(m) = metrics {
                        m.record_queue_depth(1);
                    }
                    wake_ui(hwnd_raw, wake_pending);
                }
                ok
            });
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

fn resolve_type_and_icon_off_thread(req: &IconRequest) -> IconTypeInfo {
    let mut sfi = SHFILEINFOW::default();
    let wide: Vec<u16> = req.query_path.encode_utf16().chain(Some(0)).collect();
    let size_flag = if req.dpi >= 144 {
        SHGFI_LARGEICON
    } else {
        SHGFI_SMALLICON
    };
    let fallback_attrs = if req.is_dir {
        FILE_ATTRIBUTE_DIRECTORY.0
    } else {
        FILE_ATTRIBUTE_NORMAL.0
    };

    let mut res = if !req.use_file_attrs {
        unsafe {
            SHGetFileInfoW(
                PCWSTR(wide.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(0),
                Some(&mut sfi),
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | size_flag | SHGFI_TYPENAME,
            )
        }
    } else {
        0
    };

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
    } else if req.is_dir {
        "File folder".to_string()
    } else {
        "File".to_string()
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
}
