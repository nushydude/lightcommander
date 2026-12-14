use crate::fs::archive::{ArchiveFormat, compress_to_archive_sta, extract_archive_sta};
use crate::fs::recycle_bin::{
    delete_recycle_items_sta, empty_recycle_bin_sta, restore_recycle_items_sta,
};
use crate::model::location::WidePath;
pub use crate::shell::transfer::{ConflictPrompt, TransferControl, WM_APP_OPS_CONFLICT};
use crate::shell::transfer::{execute_native_transfer, execute_permanent_delete};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use windows::Win32::Foundation::{E_ABORT, HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Threading::{GetCurrentThreadId, INFINITE};
use windows::Win32::UI::Shell::{
    FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_RENAMEONCOLLISION, FOF_SILENT,
    FOFX_ADDUNDORECORD, FOFX_RECYCLEONDELETE, FileOperation, IFileOperation,
    IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem,
    SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PostMessageW, PostThreadMessageW, QS_ALLINPUT,
    TranslateMessage, WM_APP, WM_QUIT,
};
use windows::core::{HRESULT, PCWSTR, Ref, Result, implement};

pub const WM_APP_OPS_DONE: u32 = WM_APP + 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteVerb {
    Copy,
    Move,
    Recycle,
    PermanentDelete,
    RestoreRecycle,
    DeleteFromRecycle,
    EmptyRecycleBin,
    CompressZip,
    Compress7z,
    ExtractArchive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemStatus {
    Completed,
    Skipped,
    Cancelled,
    Failed(i32),
    Unknown,
}

#[derive(Clone, Debug)]
pub struct ItemOutcome {
    pub source: String,
    pub destination: Option<String>,
    pub status: ItemStatus,
}

#[derive(Clone, Debug)]
pub struct WriteRequest {
    pub operation_id: u64,
    pub verb: WriteVerb,
    pub sources: Vec<WidePath>,
    pub destination: Option<WidePath>,
    pub rename_on_collision: bool,
    pub owner_hwnd: isize,
}

#[derive(Clone, Debug)]
pub struct WriteResult {
    pub operation_id: u64,
    pub verb: WriteVerb,
    pub outcomes: Vec<ItemOutcome>,
    pub aborted: bool,
    pub affected_locations: Vec<WidePath>,
    pub error_message: Option<String>,
}

impl WriteResult {
    pub fn summary_counts(&self) -> (usize, usize, usize, usize, usize) {
        let (mut ok, mut skip, mut cancel, mut fail, mut unk) = (0, 0, 0, 0, 0);
        for o in &self.outcomes {
            match o.status {
                ItemStatus::Completed => ok += 1,
                ItemStatus::Skipped => skip += 1,
                ItemStatus::Cancelled => cancel += 1,
                ItemStatus::Failed(_) => fail += 1,
                ItemStatus::Unknown => unk += 1,
            }
        }
        (ok, skip, cancel, fail, unk)
    }
}

pub fn should_acknowledge_ole_move(res: &WriteResult) -> bool {
    res.verb == WriteVerb::Move
        && !res.aborted
        && !res.outcomes.is_empty()
        && res
            .outcomes
            .iter()
            .all(|o| o.status == ItemStatus::Completed)
}

#[implement(IFileOperationProgressSink)]
struct OpProgressSink {
    cancel_requested: Arc<AtomicBool>,
    outcomes: Mutex<Vec<ItemOutcome>>,
    saw_aborted: AtomicBool,
}

impl OpProgressSink {
    fn new(cancel_requested: Arc<AtomicBool>) -> Self {
        Self {
            cancel_requested,
            outcomes: Mutex::new(Vec::new()),
            saw_aborted: AtomicBool::new(false),
        }
    }

    fn record_item(
        &self,
        item: &Ref<'_, IShellItem>,
        hr: HRESULT,
        recycled_check: Option<&Ref<'_, IShellItem>>,
    ) {
        let name = shell_item_path_or_name(item);
        let status = if hr.is_ok() {
            if let Some(new_item) = recycled_check {
                if new_item.is_none() {
                    ItemStatus::Unknown
                } else {
                    ItemStatus::Completed
                }
            } else {
                ItemStatus::Completed
            }
        } else if hr == E_ABORT || hr.0 == 0x800704C7u32 as i32 {
            self.saw_aborted.store(true, Ordering::Release);
            ItemStatus::Cancelled
        } else {
            ItemStatus::Failed(hr.0)
        };
        if let Ok(mut g) = self.outcomes.lock() {
            g.push(ItemOutcome {
                source: name,
                destination: None,
                status,
            });
        }
    }
}

impl IFileOperationProgressSink_Impl for OpProgressSink_Impl {
    fn StartOperations(&self) -> Result<()> {
        if self.cancel_requested.load(Ordering::Acquire) {
            self.saw_aborted.store(true, Ordering::Release);
            return Err(windows::core::Error::from(E_ABORT));
        }
        Ok(())
    }

    fn FinishOperations(&self, hrresult: HRESULT) -> Result<()> {
        if hrresult == E_ABORT || hrresult.0 == 0x800704C7u32 as i32 {
            self.saw_aborted.store(true, Ordering::Release);
        }
        Ok(())
    }

    fn PreRenameItem(
        &self,
        _dwflags: u32,
        _psiitem: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
    ) -> Result<()> {
        Ok(())
    }

    fn PostRenameItem(
        &self,
        _dwflags: u32,
        _psiitem: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
        _hrrename: HRESULT,
        _psinewlycreated: Ref<'_, IShellItem>,
    ) -> Result<()> {
        Ok(())
    }

    fn PreMoveItem(
        &self,
        _dwflags: u32,
        _psiitem: Ref<'_, IShellItem>,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
    ) -> Result<()> {
        if self.cancel_requested.load(Ordering::Acquire) {
            self.saw_aborted.store(true, Ordering::Release);
            return Err(windows::core::Error::from(E_ABORT));
        }
        Ok(())
    }

    fn PostMoveItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<'_, IShellItem>,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
        hrmove: HRESULT,
        _psinewlycreated: Ref<'_, IShellItem>,
    ) -> Result<()> {
        self.record_item(&psiitem, hrmove, None);
        Ok(())
    }

    fn PreCopyItem(
        &self,
        _dwflags: u32,
        _psiitem: Ref<'_, IShellItem>,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
    ) -> Result<()> {
        if self.cancel_requested.load(Ordering::Acquire) {
            self.saw_aborted.store(true, Ordering::Release);
            return Err(windows::core::Error::from(E_ABORT));
        }
        Ok(())
    }

    fn PostCopyItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<'_, IShellItem>,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
        hrcopy: HRESULT,
        _psinewlycreated: Ref<'_, IShellItem>,
    ) -> Result<()> {
        self.record_item(&psiitem, hrcopy, None);
        Ok(())
    }

    fn PreDeleteItem(&self, _dwflags: u32, _psiitem: Ref<'_, IShellItem>) -> Result<()> {
        if self.cancel_requested.load(Ordering::Acquire) {
            self.saw_aborted.store(true, Ordering::Release);
            return Err(windows::core::Error::from(E_ABORT));
        }
        Ok(())
    }

    fn PostDeleteItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<'_, IShellItem>,
        hrdelete: HRESULT,
        psinewlycreated: Ref<'_, IShellItem>,
    ) -> Result<()> {
        self.record_item(&psiitem, hrdelete, Some(&psinewlycreated));
        Ok(())
    }

    fn PreNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
    ) -> Result<()> {
        Ok(())
    }

    fn PostNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
        _psztemplatename: &PCWSTR,
        _dwfileattributes: u32,
        _hrnew: HRESULT,
        _psinewitem: Ref<'_, IShellItem>,
    ) -> Result<()> {
        Ok(())
    }

    fn UpdateProgress(&self, _iworktotal: u32, _iworksofar: u32) -> Result<()> {
        if self.cancel_requested.load(Ordering::Acquire) {
            self.saw_aborted.store(true, Ordering::Release);
            return Err(windows::core::Error::from(E_ABORT));
        }
        Ok(())
    }

    fn ResetTimer(&self) -> Result<()> {
        Ok(())
    }

    fn PauseTimer(&self) -> Result<()> {
        Ok(())
    }

    fn ResumeTimer(&self) -> Result<()> {
        Ok(())
    }
}

fn shell_item_path_or_name(item: &Ref<'_, IShellItem>) -> String {
    let Some(si) = item.as_ref() else {
        return String::new();
    };
    unsafe {
        if let Ok(pw) = si.GetDisplayName(SIGDN_FILESYSPATH) {
            let s = WidePath::from_slice(pw.as_wide()).to_string_lossy();
            CoTaskMemFree(Some(pw.0 as *const _));
            return s;
        }
    }
    String::new()
}

pub struct OpsStaHost {
    sta_thread_id: u32,
    next_op_id: AtomicU64,
    busy: Arc<AtomicBool>,
    cancel_requested: Arc<AtomicBool>,
    pending_request: Arc<Mutex<Option<WriteRequest>>>,
    active_transfer: Arc<Mutex<Option<Arc<TransferControl>>>>,
    results_queue: Arc<Mutex<VecDeque<WriteResult>>>,
    exited: Arc<(Mutex<bool>, Condvar)>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

const WM_STA_WORK: u32 = WM_APP + 10;

struct StaExitSignal(Arc<(Mutex<bool>, Condvar)>);

impl Drop for StaExitSignal {
    fn drop(&mut self) {
        if let Ok(mut done) = self.0.0.lock() {
            *done = true;
            self.0.1.notify_all();
        }
    }
}

impl OpsStaHost {
    pub fn start() -> Arc<Self> {
        let busy = Arc::new(AtomicBool::new(false));
        let cancel_requested = Arc::new(AtomicBool::new(false));
        let pending_request = Arc::new(Mutex::new(None));
        let active_transfer: Arc<Mutex<Option<Arc<TransferControl>>>> = Arc::new(Mutex::new(None));
        let results_queue = Arc::new(Mutex::new(VecDeque::new()));
        let exited = Arc::new((Mutex::new(false), Condvar::new()));

        let (tx, rx) = std::sync::mpsc::channel::<u32>();
        let b_c = Arc::clone(&busy);
        let c_c = Arc::clone(&cancel_requested);
        let p_c = Arc::clone(&pending_request);
        let t_c = Arc::clone(&active_transfer);
        let r_c = Arc::clone(&results_queue);
        let e_c = Arc::clone(&exited);

        let handle = thread::Builder::new()
            .name("lc-ops-sta".into())
            .spawn(move || unsafe {
                let _exit_signal = StaExitSignal(e_c);
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
                let tid = GetCurrentThreadId();
                // Ensure message queue is created before sending thread id
                let mut msg = MSG::default();
                let _ = windows::Win32::UI::WindowsAndMessaging::PeekMessageW(
                    &mut msg, None, 0, 0, PM_REMOVE,
                );
                let _ = tx.send(tid);

                loop {
                    let wait = windows::Win32::UI::WindowsAndMessaging::MsgWaitForMultipleObjects(
                        None,
                        false,
                        INFINITE,
                        QS_ALLINPUT,
                    );
                    let _ = wait;
                    while windows::Win32::UI::WindowsAndMessaging::PeekMessageW(
                        &mut msg, None, 0, 0, PM_REMOVE,
                    )
                    .as_bool()
                    {
                        if msg.message == WM_QUIT {
                            CoUninitialize();
                            return;
                        }
                        if msg.message == WM_STA_WORK {
                            let req_opt = p_c.lock().ok().and_then(|mut g| g.take());
                            if let Some(req) = req_opt {
                                let ctrl_opt = t_c.lock().ok().and_then(|g| g.clone());
                                let res = execute_on_sta_with_control(&req, &c_c, ctrl_opt);
                                if let Ok(mut g) = t_c.lock() {
                                    *g = None;
                                }
                                let owner = HWND(req.owner_hwnd as *mut _);
                                if let Ok(mut q) = r_c.lock() {
                                    q.push_back(res);
                                }
                                b_c.store(false, Ordering::Release);
                                c_c.store(false, Ordering::Release);
                                if !owner.0.is_null() {
                                    let _ = PostMessageW(
                                        Some(owner),
                                        WM_APP_OPS_DONE,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                            }
                            continue;
                        }
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            })
            .expect("spawn STA ops thread");

        let tid = rx.recv().unwrap_or(0);
        Arc::new(Self {
            sta_thread_id: tid,
            next_op_id: AtomicU64::new(1),
            busy,
            cancel_requested,
            pending_request,
            active_transfer,
            results_queue,
            exited,
            thread: Mutex::new(Some(handle)),
        })
    }

    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    pub fn active_transfer(&self) -> Option<Arc<TransferControl>> {
        self.active_transfer.lock().ok().and_then(|g| g.clone())
    }

    pub fn request_cancel(&self) {
        self.cancel_requested.store(true, Ordering::Release);
        if let Some(ctrl) = self.active_transfer() {
            ctrl.request_cancel();
        }
    }

    pub fn submit(
        &self,
        verb: WriteVerb,
        sources: Vec<WidePath>,
        destination: Option<WidePath>,
        rename_on_collision: bool,
        owner: HWND,
    ) -> Result<u64> {
        if self.busy.swap(true, Ordering::AcqRel) {
            return Err(windows::core::Error::new(
                E_ABORT,
                "Another file operation is already in progress.",
            ));
        }
        self.cancel_requested.store(false, Ordering::Release);
        let ctrl_opt = match verb {
            WriteVerb::Copy
            | WriteVerb::Move
            | WriteVerb::PermanentDelete
            | WriteVerb::CompressZip
            | WriteVerb::Compress7z
            | WriteVerb::ExtractArchive => {
                let src_dir = if verb == WriteVerb::ExtractArchive {
                    sources
                        .first()
                        .map(|p| p.to_string_lossy())
                        .unwrap_or_default()
                } else {
                    sources
                        .first()
                        .and_then(|p| p.parent())
                        .map(|p| p.to_string_lossy())
                        .unwrap_or_default()
                };
                let dst_dir = destination
                    .as_ref()
                    .map(|d| d.to_string_lossy())
                    .unwrap_or_default();
                Some(TransferControl::new(verb, src_dir, dst_dir))
            }
            WriteVerb::Recycle
            | WriteVerb::RestoreRecycle
            | WriteVerb::DeleteFromRecycle
            | WriteVerb::EmptyRecycleBin => None,
        };
        if let Ok(mut g) = self.active_transfer.lock() {
            *g = ctrl_opt;
        }
        let op_id = self.next_op_id.fetch_add(1, Ordering::Relaxed);
        let req = WriteRequest {
            operation_id: op_id,
            verb,
            sources,
            destination,
            rename_on_collision,
            owner_hwnd: owner.0 as isize,
        };
        if let Ok(mut g) = self.pending_request.lock() {
            *g = Some(req);
        }
        unsafe {
            let _ = PostThreadMessageW(self.sta_thread_id, WM_STA_WORK, WPARAM(0), LPARAM(0));
        }
        Ok(op_id)
    }

    pub fn pop_result(&self) -> Option<WriteResult> {
        self.results_queue
            .lock()
            .ok()
            .and_then(|mut q| q.pop_front())
    }

    pub fn shutdown(&self) {
        self.request_cancel();
        unsafe {
            let _ = PostThreadMessageW(self.sta_thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(800);
        if let Ok(mut done) = self.exited.0.lock() {
            while !*done {
                let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) else {
                    break;
                };
                let (guard, wait_res) = self
                    .exited
                    .1
                    .wait_timeout(done, rem)
                    .unwrap_or_else(|e| e.into_inner());
                done = guard;
                if wait_res.timed_out() {
                    break;
                }
            }
            if *done
                && let Ok(mut g) = self.thread.lock()
                && let Some(h) = g.take()
            {
                let _ = h.join();
            }
        }
    }
}

#[cfg(test)]
pub fn execute_on_sta(req: &WriteRequest, cancel_requested: &Arc<AtomicBool>) -> WriteResult {
    execute_on_sta_with_control(req, cancel_requested, None)
}

fn execute_on_sta_with_control(
    req: &WriteRequest,
    cancel_requested: &Arc<AtomicBool>,
    transfer_control: Option<Arc<TransferControl>>,
) -> WriteResult {
    if matches!(req.verb, WriteVerb::Copy | WriteVerb::Move) {
        let ctrl = transfer_control.unwrap_or_else(|| {
            let src_dir = req
                .sources
                .first()
                .and_then(|p| p.parent())
                .map(|p| p.to_string_lossy())
                .unwrap_or_default();
            let dst_dir = req
                .destination
                .as_ref()
                .map(|d| d.to_string_lossy())
                .unwrap_or_default();
            TransferControl::new(req.verb, src_dir, dst_dir)
        });
        if cancel_requested.load(Ordering::Acquire) {
            ctrl.request_cancel();
        }
        return execute_native_transfer(req, &ctrl);
    }

    if req.verb == WriteVerb::PermanentDelete {
        let ctrl = transfer_control.unwrap_or_else(|| {
            let src_dir = req
                .sources
                .first()
                .and_then(|p| p.parent())
                .map(|p| p.to_string_lossy())
                .unwrap_or_default();
            TransferControl::new(req.verb, src_dir, String::new())
        });
        if cancel_requested.load(Ordering::Acquire) {
            ctrl.request_cancel();
        }
        return execute_permanent_delete(req, &ctrl);
    }

    if matches!(req.verb, WriteVerb::CompressZip | WriteVerb::Compress7z) {
        let format = if req.verb == WriteVerb::CompressZip {
            ArchiveFormat::Zip
        } else {
            ArchiveFormat::SevenZ
        };
        let Some(ref dest_archive) = req.destination else {
            return WriteResult {
                operation_id: req.operation_id,
                verb: req.verb,
                outcomes: Vec::new(),
                aborted: false,
                affected_locations: Vec::new(),
                error_message: Some("Missing destination archive path.".to_string()),
            };
        };
        let ctrl = transfer_control.unwrap_or_else(|| {
            let src_dir = req
                .sources
                .first()
                .and_then(|p| p.parent())
                .map(|p| p.to_string_lossy())
                .unwrap_or_default();
            TransferControl::new(req.verb, src_dir, dest_archive.to_string_lossy())
        });
        if cancel_requested.load(Ordering::Acquire) {
            ctrl.request_cancel();
        }
        let (outcomes, affected_locations, error_message) =
            compress_to_archive_sta(&req.sources, dest_archive, format, &ctrl);
        return WriteResult {
            operation_id: req.operation_id,
            verb: req.verb,
            outcomes,
            aborted: ctrl.is_cancelled(),
            affected_locations,
            error_message,
        };
    }

    if req.verb == WriteVerb::ExtractArchive {
        let (Some(archive_path), Some(dest_dir)) = (req.sources.first(), req.destination.as_ref())
        else {
            return WriteResult {
                operation_id: req.operation_id,
                verb: req.verb,
                outcomes: Vec::new(),
                aborted: false,
                affected_locations: Vec::new(),
                error_message: Some("Missing archive or destination folder.".to_string()),
            };
        };
        let inner_filter: Vec<String> = req
            .sources
            .iter()
            .skip(1)
            .map(|p| p.to_string_lossy())
            .collect();
        let ctrl = transfer_control.unwrap_or_else(|| {
            TransferControl::new(
                req.verb,
                archive_path.to_string_lossy(),
                dest_dir.to_string_lossy(),
            )
        });
        if cancel_requested.load(Ordering::Acquire) {
            ctrl.request_cancel();
        }
        let owner = HWND(req.owner_hwnd as *mut _);
        let (outcomes, affected_locations, error_message) =
            extract_archive_sta(archive_path, dest_dir, &inner_filter, owner, &ctrl);
        return WriteResult {
            operation_id: req.operation_id,
            verb: req.verb,
            outcomes,
            aborted: ctrl.is_cancelled(),
            affected_locations,
            error_message,
        };
    }

    if req.verb == WriteVerb::RestoreRecycle {
        let owner = HWND(req.owner_hwnd as *mut _);
        let (outcomes, affected_locations, error_message) =
            restore_recycle_items_sta(&req.sources, owner, cancel_requested);
        return WriteResult {
            operation_id: req.operation_id,
            verb: req.verb,
            outcomes,
            aborted: cancel_requested.load(Ordering::Acquire),
            affected_locations,
            error_message,
        };
    }

    if req.verb == WriteVerb::DeleteFromRecycle {
        let owner = HWND(req.owner_hwnd as *mut _);
        let (outcomes, error_message) =
            delete_recycle_items_sta(&req.sources, owner, cancel_requested);
        return WriteResult {
            operation_id: req.operation_id,
            verb: req.verb,
            outcomes,
            aborted: cancel_requested.load(Ordering::Acquire),
            affected_locations: Vec::new(),
            error_message,
        };
    }

    if req.verb == WriteVerb::EmptyRecycleBin {
        let owner = HWND(req.owner_hwnd as *mut _);
        let (outcomes, error_message) = match empty_recycle_bin_sta(owner) {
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
        return WriteResult {
            operation_id: req.operation_id,
            verb: req.verb,
            outcomes,
            aborted: false,
            affected_locations: Vec::new(),
            error_message,
        };
    }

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

    let sink_impl = OpProgressSink::new(Arc::clone(cancel_requested));
    let sink_obj = windows::core::ComObject::new(sink_impl);
    let sink_iface: IFileOperationProgressSink = sink_obj.to_interface();

    let run_res = unsafe { run_ifileop(req, &sink_iface) };
    let aborted_by_sink = sink_obj.saw_aborted.load(Ordering::Acquire);
    let mut outcomes = sink_obj
        .outcomes
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();

    let (aborted, error_message) = match run_res {
        Ok(op_aborted) => (op_aborted || aborted_by_sink, None),
        Err(e) => {
            let is_abort = e.code() == E_ABORT || e.code().0 == 0x800704C7u32 as i32;
            (is_abort || aborted_by_sink, Some(e.message()))
        }
    };

    // Reconcile any sources that never received a post-callback when aborted/failed
    if outcomes.len() < req.sources.len() {
        for s in req.sources.iter().skip(outcomes.len()) {
            outcomes.push(ItemOutcome {
                source: s.to_string_lossy(),
                destination: None,
                status: if aborted {
                    ItemStatus::Cancelled
                } else if error_message.is_some() {
                    ItemStatus::Unknown
                } else {
                    ItemStatus::Skipped
                },
            });
        }
    }

    WriteResult {
        operation_id: req.operation_id,
        verb: req.verb,
        outcomes,
        aborted,
        affected_locations: affected,
        error_message,
    }
}

unsafe fn run_ifileop(req: &WriteRequest, sink: &IFileOperationProgressSink) -> Result<bool> {
    let op: IFileOperation = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL)? };
    let owner = HWND(req.owner_hwnd as *mut _);
    if !owner.0.is_null() {
        unsafe {
            op.SetOwnerWindow(owner)?;
        }
    }

    let mut flags = FOF_ALLOWUNDO;
    if owner.0.is_null() {
        flags |= FOF_SILENT | FOF_NOERRORUI | FOF_NOCONFIRMATION;
    }
    match req.verb {
        WriteVerb::Recycle => {
            flags |= FOFX_RECYCLEONDELETE | FOFX_ADDUNDORECORD | FOF_NOCONFIRMATION | FOF_SILENT;
        }
        WriteVerb::Copy => {
            if req.rename_on_collision {
                flags |= FOF_RENAMEONCOLLISION;
            }
        }
        WriteVerb::Move
        | WriteVerb::PermanentDelete
        | WriteVerb::RestoreRecycle
        | WriteVerb::DeleteFromRecycle
        | WriteVerb::EmptyRecycleBin
        | WriteVerb::CompressZip
        | WriteVerb::Compress7z
        | WriteVerb::ExtractArchive => {}
    }
    unsafe {
        op.SetOperationFlags(flags)?;
    }

    let cookie = unsafe { op.Advise(sink)? };

    let queue_res = unsafe { queue_items(&op, req) };
    if let Err(e) = queue_res {
        unsafe {
            let _ = op.Unadvise(cookie);
        }
        return Err(e);
    }

    let perf_res = unsafe { op.PerformOperations() };
    let any_aborted = unsafe { op.GetAnyOperationsAborted() }
        .map(|b| b.as_bool())
        .unwrap_or(true);
    unsafe {
        let _ = op.Unadvise(cookie);
    }
    perf_res?;
    Ok(any_aborted)
}

unsafe fn queue_items(op: &IFileOperation, req: &WriteRequest) -> Result<()> {
    let dest_item: Option<IShellItem> = match &req.destination {
        Some(dest) => {
            let dest_z = dest.to_wide_z();
            Some(unsafe { SHCreateItemFromParsingName(PCWSTR(dest_z.as_ptr()), None)? })
        }
        None => None,
    };

    for src in &req.sources {
        let src_z = src.to_wide_z();
        let src_item: IShellItem =
            unsafe { SHCreateItemFromParsingName(PCWSTR(src_z.as_ptr()), None)? };
        match req.verb {
            WriteVerb::Copy => {
                let d = dest_item.as_ref().ok_or_else(|| {
                    windows::core::Error::new(E_ABORT, "Missing destination for copy")
                })?;
                unsafe {
                    op.CopyItem(&src_item, d, PCWSTR::null(), None)?;
                }
            }
            WriteVerb::Move => {
                let d = dest_item.as_ref().ok_or_else(|| {
                    windows::core::Error::new(E_ABORT, "Missing destination for move")
                })?;
                unsafe {
                    op.MoveItem(&src_item, d, PCWSTR::null(), None)?;
                }
            }
            WriteVerb::Recycle => unsafe {
                op.DeleteItem(&src_item, None)?;
            },
            WriteVerb::PermanentDelete
            | WriteVerb::RestoreRecycle
            | WriteVerb::DeleteFromRecycle
            | WriteVerb::EmptyRecycleBin
            | WriteVerb::CompressZip
            | WriteVerb::Compress7z
            | WriteVerb::ExtractArchive => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn wait_for_result(host: &OpsStaHost) -> WriteResult {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            if !host.is_busy()
                && let Some(r) = host.pop_result()
            {
                return r;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for OpsStaHost result");
    }

    #[test]
    fn f2_copy_move_and_same_parent_copy() {
        let root = std::env::temp_dir().join(format!("lc-ops-f2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        std::fs::write(
            root.join(".lightcommander-fixture-marker.json"),
            r#"{"fixture":"f2"}"#,
        )
        .unwrap();

        let f1 = src_dir.join("hello.txt");
        std::fs::write(&f1, b"payload").unwrap();

        let host = OpsStaHost::start();
        let f1_wp = WidePath::from_os_str(f1.as_os_str());
        let src_wp = WidePath::from_os_str(src_dir.as_os_str());
        let dst_wp = WidePath::from_os_str(dst_dir.as_os_str());

        // Same-parent copy with FOF_RENAMEONCOLLISION preserves original and creates "- Copy"
        host.submit(
            WriteVerb::Copy,
            vec![f1_wp.clone()],
            Some(src_wp.clone()),
            true,
            HWND::default(),
        )
        .unwrap();
        let r_same = wait_for_result(&host);
        assert!(!r_same.aborted);
        assert_eq!(r_same.summary_counts().0, 1);
        assert!(f1.exists());
        let copy_count = std::fs::read_dir(&src_dir).unwrap().count();
        assert_eq!(copy_count, 2);

        // Move into dst
        host.submit(
            WriteVerb::Move,
            vec![f1_wp],
            Some(dst_wp),
            false,
            HWND::default(),
        )
        .unwrap();
        let r_move = wait_for_result(&host);
        assert!(!r_move.aborted);
        assert_eq!(r_move.summary_counts().0, 1);
        assert!(!f1.exists());
        assert_eq!(
            std::fs::read(dst_dir.join("hello.txt")).unwrap(),
            b"payload"
        );

        host.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn f3_pre_cancel_and_missing_source() {
        let root = std::env::temp_dir().join(format!("lc-ops-f3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        let f1 = src_dir.join("item.txt");
        std::fs::write(&f1, b"abc").unwrap();

        let cancel_flag = Arc::new(AtomicBool::new(true));
        let req_cancel = WriteRequest {
            operation_id: 1,
            verb: WriteVerb::Copy,
            sources: vec![WidePath::from_os_str(f1.as_os_str())],
            destination: Some(WidePath::from_os_str(dst_dir.as_os_str())),
            rename_on_collision: false,
            owner_hwnd: 0,
        };
        let res = unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            let out = execute_on_sta(&req_cancel, &cancel_flag);
            CoUninitialize();
            out
        };
        assert!(res.aborted);
        assert!(!dst_dir.join("item.txt").exists());
        assert_eq!(res.outcomes[0].status, ItemStatus::Cancelled);

        // Missing source fails cleanly without panic or modal UI
        let missing = root.join("does_not_exist.txt");
        let req_missing = WriteRequest {
            operation_id: 2,
            verb: WriteVerb::Move,
            sources: vec![WidePath::from_os_str(missing.as_os_str())],
            destination: Some(WidePath::from_os_str(dst_dir.as_os_str())),
            rename_on_collision: false,
            owner_hwnd: 0,
        };
        let res_missing = unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            let out = execute_on_sta(&req_missing, &Arc::new(AtomicBool::new(false)));
            CoUninitialize();
            out
        };
        assert!(res_missing.error_message.is_some());
        assert_eq!(res_missing.outcomes.len(), 1);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn f4_recycle_file_and_junction_keeps_sentinel_intact() {
        let root = std::env::temp_dir().join(format!("lc-ops-f4-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let work_dir = root.join("work");
        let sentinel_dir = root.join("sentinel_target");
        std::fs::create_dir_all(&work_dir).unwrap();
        std::fs::create_dir_all(&sentinel_dir).unwrap();
        std::fs::write(
            root.join(".lightcommander-fixture-marker.json"),
            r#"{"fixture":"f4"}"#,
        )
        .unwrap();

        let sentinel_file = sentinel_dir.join("keep_me.txt");
        std::fs::write(&sentinel_file, b"sentinel-intact").unwrap();

        let disposable_file = work_dir.join("trash_me.txt");
        std::fs::write(&disposable_file, b"bye").unwrap();

        let junction = work_dir.join("link_to_sentinel");
        let mklink_out = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction.to_string_lossy(),
                &sentinel_dir.to_string_lossy(),
            ])
            .output()
            .expect("invoke mklink /J");
        assert!(mklink_out.status.success(), "mklink /J failed");

        let host = OpsStaHost::start();
        host.submit(
            WriteVerb::Recycle,
            vec![
                WidePath::from_os_str(disposable_file.as_os_str()),
                WidePath::from_os_str(junction.as_os_str()),
            ],
            None,
            false,
            HWND::default(),
        )
        .unwrap();
        let res = wait_for_result(&host);
        host.shutdown();

        assert!(!res.aborted, "err: {:?}", res.error_message);
        assert_eq!(res.summary_counts().0, 2, "outcomes: {:?}", res.outcomes);
        assert!(!disposable_file.exists());
        assert!(!junction.exists());
        assert!(sentinel_dir.exists());
        assert_eq!(std::fs::read(&sentinel_file).unwrap(), b"sentinel-intact");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn aud002_should_acknowledge_ole_move_contract() {
        let mk = |verb: WriteVerb, aborted: bool, statuses: &[ItemStatus]| WriteResult {
            operation_id: 1,
            verb,
            outcomes: statuses
                .iter()
                .enumerate()
                .map(|(i, &st)| ItemOutcome {
                    source: format!("C:\\src\\f{i}.txt"),
                    destination: (st == ItemStatus::Completed)
                        .then(|| format!("C:\\dst\\f{i}.txt")),
                    status: st,
                })
                .collect(),
            aborted,
            affected_locations: Vec::new(),
            error_message: None,
        };

        assert!(should_acknowledge_ole_move(&mk(
            WriteVerb::Move,
            false,
            &[ItemStatus::Completed, ItemStatus::Completed]
        )));
        assert!(!should_acknowledge_ole_move(&mk(
            WriteVerb::Copy,
            false,
            &[ItemStatus::Completed]
        )));
        assert!(!should_acknowledge_ole_move(&mk(
            WriteVerb::Move,
            true,
            &[ItemStatus::Completed]
        )));
        assert!(!should_acknowledge_ole_move(&mk(
            WriteVerb::Move,
            false,
            &[]
        )));
        assert!(!should_acknowledge_ole_move(&mk(
            WriteVerb::Move,
            false,
            &[ItemStatus::Completed, ItemStatus::Skipped]
        )));
        assert!(!should_acknowledge_ole_move(&mk(
            WriteVerb::Move,
            false,
            &[ItemStatus::Completed, ItemStatus::Failed(5)]
        )));
    }

    #[test]
    fn aud007_async_permanent_delete_per_item_outcomes_and_no_follow() {
        let root = std::env::temp_dir().join(format!("lc-aud007-pdel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let work_dir = root.join("work");
        let sentinel_dir = root.join("sentinel");
        let nested = work_dir.join("folder").join("sub");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&sentinel_dir).unwrap();

        let f_ok = work_dir.join("ok.txt");
        let f_nested = nested.join("inner.txt");
        let f_missing = work_dir.join("missing.txt");
        let sentinel_file = sentinel_dir.join("keep.txt");
        std::fs::write(&f_ok, b"1").unwrap();
        std::fs::write(&f_nested, b"2").unwrap();
        std::fs::write(&sentinel_file, b"safe").unwrap();

        let junction = work_dir.join("junc");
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

        let host = OpsStaHost::start();
        host.submit(
            WriteVerb::PermanentDelete,
            vec![
                WidePath::from_os_str(f_missing.as_os_str()),
                WidePath::from_os_str(f_ok.as_os_str()),
                WidePath::from_os_str(work_dir.join("folder").as_os_str()),
                WidePath::from_os_str(junction.as_os_str()),
            ],
            None,
            false,
            HWND::default(),
        )
        .unwrap();
        let res = wait_for_result(&host);
        let shutdown_start = Instant::now();
        host.shutdown();
        assert!(shutdown_start.elapsed() < Duration::from_millis(800));

        assert!(!res.aborted);
        assert_eq!(res.verb, WriteVerb::PermanentDelete);
        assert_eq!(res.outcomes.len(), 4);
        assert!(matches!(res.outcomes[0].status, ItemStatus::Failed(_)));
        assert_eq!(res.outcomes[1].status, ItemStatus::Completed);
        assert_eq!(res.outcomes[2].status, ItemStatus::Completed);
        assert_eq!(res.outcomes[3].status, ItemStatus::Completed);
        assert!(!f_ok.exists());
        assert!(!work_dir.join("folder").exists());
        assert!(!junction.exists());
        assert_eq!(std::fs::read(&sentinel_file).unwrap(), b"safe");

        let _ = std::fs::remove_dir_all(&root);
    }
}
