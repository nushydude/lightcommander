use crate::fs::archive::{
    ArchiveError, ArchiveFormat, compress_to_archive_sta, extract_archive_sta_with_password,
};
use crate::fs::recycle_bin::{delete_recycle_items_sta, restore_recycle_items_sta};
use crate::model::location::WidePath;
pub use crate::shell::transfer::{
    ConflictPrompt, LockedFilePrompt, LockedFileResolution, TransferControl, WM_APP_OPS_CONFLICT,
    WM_APP_OPS_LOCKED,
};
use crate::shell::transfer::{
    TransferPhase, execute_empty_recycle_bin, execute_native_transfer, execute_permanent_delete,
};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use windows::Win32::Foundation::{E_ABORT, HWND, LPARAM, S_OK, WPARAM};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows::Win32::System::Com::{
    BIND_OPTS, BIND_OPTS3, CLSCTX_ALL, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED,
    COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoGetObject, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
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
use windows::core::{HRESULT, PCWSTR, Ref, Result, implement, w};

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
    pub password: Option<String>,
}

#[derive(Clone, Debug)]
pub struct WriteResult {
    pub operation_id: u64,
    pub verb: WriteVerb,
    pub outcomes: Vec<ItemOutcome>,
    pub aborted: bool,
    pub affected_locations: Vec<WidePath>,
    pub error_message: Option<String>,
    pub completed_pairs: Vec<(WidePath, WidePath)>,
    pub archive_password_needed: Option<bool>,
    /// A transfer merged into a folder that already existed, even if it then failed or was
    /// cancelled. Undo history from before it is no longer safe to replay.
    pub merged_into_existing: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElevatedVerb {
    Copy,
    Move,
    Delete,
    Recycle,
    #[allow(dead_code)]
    Rename,
    #[allow(dead_code)]
    NewFolder,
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
    transfer_control: Option<Arc<TransferControl>>,
    outcomes: Mutex<Vec<ItemOutcome>>,
    saw_aborted: AtomicBool,
}

impl OpProgressSink {
    fn new(
        cancel_requested: Arc<AtomicBool>,
        transfer_control: Option<Arc<TransferControl>>,
    ) -> Self {
        Self {
            cancel_requested,
            transfer_control,
            outcomes: Mutex::new(Vec::new()),
            saw_aborted: AtomicBool::new(false),
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancel_requested.load(Ordering::Acquire)
            || self
                .transfer_control
                .as_ref()
                .is_some_and(|c| c.is_cancelled())
    }

    fn record_item(
        &self,
        item: &Ref<'_, IShellItem>,
        hr: HRESULT,
        recycled_check: Option<&Ref<'_, IShellItem>>,
    ) {
        let name = shell_item_path_or_name(item);
        let mut destination = None;
        let status = if hr.is_ok() {
            if let Some(new_item) = recycled_check {
                if new_item.is_none() {
                    ItemStatus::Unknown
                } else {
                    let dp = shell_item_path_or_name(new_item);
                    if !dp.is_empty() {
                        destination = Some(dp);
                    }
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
                source: name.clone(),
                destination,
                status,
            });
            let done = g.len() as u64;
            if let Some(ref ctrl) = self.transfer_control {
                let leaf = name.rsplit('\\').next().unwrap_or(&name).to_string();
                ctrl.update_state(|s| {
                    s.phase = TransferPhase::Transferring;
                    s.files_done = done;
                    if !leaf.is_empty() {
                        s.current_item = leaf;
                    }
                });
            }
        }
    }
}

impl IFileOperationProgressSink_Impl for OpProgressSink_Impl {
    fn StartOperations(&self) -> Result<()> {
        if self.is_cancelled() {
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
        if self.is_cancelled() {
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
        if self.is_cancelled() {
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
        if self.is_cancelled() {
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

    fn UpdateProgress(&self, iworktotal: u32, iworksofar: u32) -> Result<()> {
        if self.is_cancelled() {
            self.saw_aborted.store(true, Ordering::Release);
            return Err(windows::core::Error::from(E_ABORT));
        }
        if let Some(ref ctrl) = self.transfer_control {
            ctrl.update_state(|s| {
                s.phase = TransferPhase::Transferring;
                if iworktotal > 0 {
                    s.bytes_total = iworktotal as u64;
                    s.bytes_done = (iworksofar as u64).min(iworktotal as u64);
                }
            });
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InFlightOp {
    pub verb: WriteVerb,
    pub sources: Vec<WidePath>,
    pub destination: Option<WidePath>,
}

/// Immutable snapshot of currently executing and queued `OpsStaHost` operations,
/// used by the UI thread for zero-I/O conflict gating without blocking unrelated commands.
#[derive(Clone, Debug, Default)]
pub struct InFlightOpsSnapshot {
    ops: Vec<InFlightOp>,
}

fn normalize_conflict_path(path: &WidePath) -> String {
    let raw = path.to_string_lossy();
    let stripped = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw
    };
    let trimmed = stripped.trim_end_matches(['\\', '/']);
    if trimmed.len() == 2 && trimmed.as_bytes().get(1) == Some(&b':') {
        format!("{trimmed}\\").to_ascii_lowercase()
    } else {
        trimmed.to_lowercase()
    }
}

/// O(depth) ancestor-indexed path set so `blocks_selection` runs in O((M + N) * depth) instead
/// of O(M * N) when checking large selections against large in-flight batches.
struct ConflictPathSet {
    exact: std::collections::HashSet<String>,
    ancestors: std::collections::HashSet<String>,
}

impl ConflictPathSet {
    fn new() -> Self {
        Self {
            exact: std::collections::HashSet::new(),
            ancestors: std::collections::HashSet::new(),
        }
    }

    fn insert_path(&mut self, norm: String) {
        if norm.is_empty() {
            return;
        }
        Self::for_each_proper_ancestor(&norm, |anc| {
            self.ancestors.insert(anc.to_string());
        });
        self.exact.insert(norm);
    }

    fn overlaps(&self, norm: &str) -> bool {
        if norm.is_empty() {
            return false;
        }
        if self.exact.contains(norm) || self.ancestors.contains(norm) {
            return true;
        }
        let mut hit = false;
        Self::for_each_proper_ancestor(norm, |anc| {
            if !hit && self.exact.contains(anc) {
                hit = true;
            }
        });
        hit
    }

    fn for_each_proper_ancestor(norm: &str, mut f: impl FnMut(&str)) {
        for (pos, _) in norm.rmatch_indices('\\') {
            if pos == 0 {
                continue;
            }
            let prefix = &norm[..pos];
            // Keep trailing slash for drive roots (`c:\`) so `c:\` matches `normalize_conflict_path`.
            if prefix.len() == 2 && prefix.as_bytes()[1] == b':' {
                f(&norm[..=pos]);
            } else if !prefix.is_empty() && prefix != r"\" {
                f(prefix);
            }
        }
    }
}

fn is_same_or_ancestor_norm(ancestor: &str, candidate: &str) -> bool {
    if ancestor.is_empty() || candidate.is_empty() {
        return false;
    }
    if ancestor == candidate {
        return true;
    }
    if ancestor.ends_with('\\') {
        candidate.starts_with(ancestor)
    } else {
        candidate.starts_with(ancestor) && candidate.as_bytes().get(ancestor.len()) == Some(&b'\\')
    }
}

fn paths_overlap_norm(a: &str, b: &str) -> bool {
    is_same_or_ancestor_norm(a, b) || is_same_or_ancestor_norm(b, a)
}

fn is_source_mutating_verb(verb: WriteVerb) -> bool {
    matches!(
        verb,
        WriteVerb::Move
            | WriteVerb::Recycle
            | WriteVerb::PermanentDelete
            | WriteVerb::DeleteFromRecycle
            | WriteVerb::RestoreRecycle
            | WriteVerb::EmptyRecycleBin
    )
}

impl InFlightOpsSnapshot {
    #[cfg(test)]
    pub fn from_ops(ops: Vec<InFlightOp>) -> Self {
        Self { ops }
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// Creating a new folder or file inside `dir` is safe unless `dir` (or an ancestor)
    /// is being moved or deleted by an in-flight operation.
    pub fn blocks_new_item_in_dir(&self, dir: &WidePath) -> bool {
        if self.ops.is_empty() {
            return false;
        }
        let dir_n = normalize_conflict_path(dir);
        for op in &self.ops {
            if !is_source_mutating_verb(op.verb) {
                continue;
            }
            for src in &op.sources {
                let src_n = normalize_conflict_path(src);
                if is_same_or_ancestor_norm(&src_n, &dir_n) {
                    return true;
                }
            }
        }
        false
    }

    /// Protects pending transfer targets and active sources when committing a specific child path
    /// (e.g. a newly created folder/file name or rename destination).
    pub fn conflicts_with_proposed_child(&self, proposed_path: &WidePath) -> bool {
        if self.ops.is_empty() {
            return false;
        }
        let prop_n = normalize_conflict_path(proposed_path);
        for op in &self.ops {
            for src in &op.sources {
                let src_n = normalize_conflict_path(src);
                if paths_overlap_norm(&prop_n, &src_n) {
                    return true;
                }
            }
            if let Some(ref dest) = op.destination {
                match op.verb {
                    WriteVerb::Copy | WriteVerb::Move => {
                        for src in &op.sources {
                            let planned = dest.join_child(src.file_name_u16());
                            let planned_n = normalize_conflict_path(&planned);
                            if paths_overlap_norm(&prop_n, &planned_n) {
                                return true;
                            }
                        }
                    }
                    WriteVerb::CompressZip | WriteVerb::Compress7z | WriteVerb::ExtractArchive => {
                        let dest_n = normalize_conflict_path(dest);
                        if paths_overlap_norm(&prop_n, &dest_n) {
                            return true;
                        }
                    }
                    _ => {}
                }
            }
        }
        false
    }

    /// Renaming `target_path` (optionally to `new_path`) is blocked if it overlaps any
    /// in-flight source, destination folder/file, or their ancestors.
    pub fn blocks_rename(&self, target_path: &WidePath, new_path: Option<&WidePath>) -> bool {
        if self.ops.is_empty() {
            return false;
        }
        let tgt_n = normalize_conflict_path(target_path);
        for op in &self.ops {
            for src in &op.sources {
                let src_n = normalize_conflict_path(src);
                if paths_overlap_norm(&tgt_n, &src_n) {
                    return true;
                }
            }
            if let Some(ref dest) = op.destination {
                let dest_n = normalize_conflict_path(dest);
                if is_same_or_ancestor_norm(&tgt_n, &dest_n) {
                    return true;
                }
                if matches!(op.verb, WriteVerb::Copy | WriteVerb::Move) {
                    for src in &op.sources {
                        let planned = dest.join_child(src.file_name_u16());
                        let planned_n = normalize_conflict_path(&planned);
                        if paths_overlap_norm(&tgt_n, &planned_n) {
                            return true;
                        }
                    }
                } else if paths_overlap_norm(&tgt_n, &dest_n) {
                    return true;
                }
            }
        }
        if let Some(np) = new_path
            && self.conflicts_with_proposed_child(np)
        {
            return true;
        }
        false
    }

    /// Check whether operating on `sources` conflicts with in-flight jobs.
    /// When `is_mutating_source` is true (Move, Cut, Delete, Multi-Rename), any overlap with
    /// an active source or destination is blocked. When false (Copy, Duplicate, Compress, Extract),
    /// only overlap with a destructive/moving source or active archive write destination is blocked.
    pub fn blocks_selection(&self, sources: &[WidePath], is_mutating_source: bool) -> bool {
        if self.ops.is_empty() || sources.is_empty() {
            return false;
        }
        let mut overlap_set = ConflictPathSet::new();
        let mut dest_ancestors = std::collections::HashSet::new();
        for op in &self.ops {
            if is_mutating_source {
                for src in &op.sources {
                    overlap_set.insert_path(normalize_conflict_path(src));
                }
                if let Some(ref dest) = op.destination {
                    let dest_n = normalize_conflict_path(dest);
                    if !dest_n.is_empty() {
                        dest_ancestors.insert(dest_n.clone());
                        ConflictPathSet::for_each_proper_ancestor(&dest_n, |anc| {
                            dest_ancestors.insert(anc.to_string());
                        });
                    }
                    if matches!(op.verb, WriteVerb::Copy | WriteVerb::Move) {
                        for src in &op.sources {
                            let planned = dest.join_child(src.file_name_u16());
                            overlap_set.insert_path(normalize_conflict_path(&planned));
                        }
                    } else {
                        overlap_set.insert_path(dest_n);
                    }
                }
            } else {
                if is_source_mutating_verb(op.verb) {
                    for src in &op.sources {
                        overlap_set.insert_path(normalize_conflict_path(src));
                    }
                }
                if matches!(op.verb, WriteVerb::CompressZip | WriteVerb::Compress7z)
                    && let Some(ref dest) = op.destination
                {
                    overlap_set.insert_path(normalize_conflict_path(dest));
                }
            }
        }
        for sel in sources {
            let sel_n = normalize_conflict_path(sel);
            if overlap_set.overlaps(&sel_n)
                || (is_mutating_source && dest_ancestors.contains(&sel_n))
            {
                return true;
            }
        }
        false
    }

    /// Empty Recycle Bin is blocked while any Recycle Bin operation is in flight so it
    /// never deletes newly recycled items outside the confirmed scope.
    pub fn blocks_recycle_bin_empty(&self) -> bool {
        self.ops.iter().any(|op| {
            matches!(
                op.verb,
                WriteVerb::Recycle
                    | WriteVerb::RestoreRecycle
                    | WriteVerb::DeleteFromRecycle
                    | WriteVerb::EmptyRecycleBin
            )
        })
    }

    /// Restore/Delete specific Recycle Bin items is blocked if EmptyRecycleBin is running
    /// or if any of those items are already in flight.
    pub fn blocks_recycle_items(&self, items: &[WidePath]) -> bool {
        if self.ops.is_empty() {
            return false;
        }
        if self
            .ops
            .iter()
            .any(|op| op.verb == WriteVerb::EmptyRecycleBin)
        {
            return true;
        }
        for item in items {
            let item_n = normalize_conflict_path(item);
            for op in &self.ops {
                if matches!(
                    op.verb,
                    WriteVerb::RestoreRecycle | WriteVerb::DeleteFromRecycle
                ) && op
                    .sources
                    .iter()
                    .any(|s| normalize_conflict_path(s) == item_n)
                {
                    return true;
                }
            }
        }
        false
    }
}

type QueuedWrite = (WriteRequest, Arc<TransferControl>);

pub struct OpsStaHost {
    sta_thread_id: u32,
    next_op_id: AtomicU64,
    busy: Arc<AtomicBool>,
    cancel_requested: Arc<AtomicBool>,
    pending_queue: Arc<Mutex<VecDeque<QueuedWrite>>>,
    active_transfer: Arc<Mutex<Option<Arc<TransferControl>>>>,
    active_request: Arc<Mutex<Option<WriteRequest>>>,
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

fn build_transfer_control(
    verb: WriteVerb,
    sources: &[WidePath],
    destination: Option<&WidePath>,
) -> Arc<TransferControl> {
    let src_dir = if verb == WriteVerb::ExtractArchive {
        sources
            .first()
            .map(|p| p.to_string_lossy())
            .unwrap_or_default()
    } else if matches!(
        verb,
        WriteVerb::RestoreRecycle | WriteVerb::DeleteFromRecycle | WriteVerb::EmptyRecycleBin
    ) {
        "Recycle Bin".to_string()
    } else {
        sources
            .first()
            .and_then(|p| p.parent())
            .map(|p| p.to_string_lossy())
            .unwrap_or_default()
    };
    let dst_dir = if verb == WriteVerb::Recycle {
        "Recycle Bin".to_string()
    } else {
        destination.map(|d| d.to_string_lossy()).unwrap_or_default()
    };
    let ctrl = TransferControl::new(verb, src_dir, dst_dir);
    if matches!(
        verb,
        WriteVerb::Recycle | WriteVerb::RestoreRecycle | WriteVerb::DeleteFromRecycle
    ) {
        let total = sources.len().max(1) as u64;
        ctrl.update_state(|s| {
            s.files_total = total;
        });
    }
    ctrl
}

impl OpsStaHost {
    pub fn start() -> Arc<Self> {
        let busy = Arc::new(AtomicBool::new(false));
        let cancel_requested = Arc::new(AtomicBool::new(false));
        let pending_queue: Arc<Mutex<VecDeque<QueuedWrite>>> =
            Arc::new(Mutex::new(VecDeque::new()));
        let active_transfer: Arc<Mutex<Option<Arc<TransferControl>>>> = Arc::new(Mutex::new(None));
        let active_request: Arc<Mutex<Option<WriteRequest>>> = Arc::new(Mutex::new(None));
        let results_queue = Arc::new(Mutex::new(VecDeque::new()));
        let exited = Arc::new((Mutex::new(false), Condvar::new()));

        let (tx, rx) = std::sync::mpsc::channel::<u32>();
        let b_c = Arc::clone(&busy);
        let c_c = Arc::clone(&cancel_requested);
        let p_c = Arc::clone(&pending_queue);
        let t_c = Arc::clone(&active_transfer);
        let req_c = Arc::clone(&active_request);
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
                            loop {
                                let next_item = {
                                    let Ok(mut q) = p_c.lock() else {
                                        break;
                                    };
                                    let item = q.pop_front();
                                    let rem = q.len();
                                    if let Some((ref req, ref ctrl)) = item {
                                        ctrl.set_queued_count(rem);
                                        if let Ok(mut g) = t_c.lock() {
                                            *g = Some(Arc::clone(ctrl));
                                        }
                                        if let Ok(mut g) = req_c.lock() {
                                            *g = Some(req.clone());
                                        }
                                        c_c.store(false, Ordering::Release);
                                    } else {
                                        if let Ok(mut g) = t_c.lock() {
                                            *g = None;
                                        }
                                        if let Ok(mut g) = req_c.lock() {
                                            *g = None;
                                        }
                                        b_c.store(false, Ordering::Release);
                                        c_c.store(false, Ordering::Release);
                                    }
                                    item
                                };
                                let Some((req, ctrl)) = next_item else {
                                    break;
                                };
                                let res = execute_on_sta_with_control(&req, &c_c, Some(ctrl));
                                let owner = HWND(req.owner_hwnd as *mut _);
                                if let Ok(mut q) = r_c.lock() {
                                    q.push_back(res);
                                }
                                // Keep `busy` true until queue is verified empty on next iteration,
                                // except update busy right before posting WM_APP_OPS_DONE if queue is empty
                                // so UI sees !is_busy() immediately upon handling WM_APP_OPS_DONE.
                                let has_more = match p_c.lock() {
                                    Ok(q) => {
                                        if q.is_empty() {
                                            if let Ok(mut g) = t_c.lock() {
                                                *g = None;
                                            }
                                            if let Ok(mut g) = req_c.lock() {
                                                *g = None;
                                            }
                                            b_c.store(false, Ordering::Release);
                                            c_c.store(false, Ordering::Release);
                                            false
                                        } else {
                                            true
                                        }
                                    }
                                    Err(_) => {
                                        if let Ok(mut g) = req_c.lock() {
                                            *g = None;
                                        }
                                        b_c.store(false, Ordering::Release);
                                        c_c.store(false, Ordering::Release);
                                        false
                                    }
                                };
                                if !owner.0.is_null() {
                                    let _ = PostMessageW(
                                        Some(owner),
                                        WM_APP_OPS_DONE,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                                if !has_more {
                                    break;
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
            pending_queue,
            active_transfer,
            active_request,
            results_queue,
            exited,
            thread: Mutex::new(Some(handle)),
        })
    }

    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    pub fn queued_count(&self) -> usize {
        self.pending_queue.lock().map(|q| q.len()).unwrap_or(0)
    }

    pub fn active_transfer(&self) -> Option<Arc<TransferControl>> {
        self.active_transfer.lock().ok().and_then(|g| g.clone())
    }

    /// Snapshot currently running and queued operations for conflict-aware command gating.
    /// Locks `pending_queue` before `active_request` (matching the STA handoff lock order) so an
    /// operation transitioning from queued -> active is never missed.
    pub fn in_flight_snapshot(&self) -> InFlightOpsSnapshot {
        if !self.is_busy() {
            return InFlightOpsSnapshot::default();
        }
        let mut ops = Vec::new();
        if let Ok(q) = self.pending_queue.lock() {
            if let Ok(g) = self.active_request.lock()
                && let Some(ref req) = *g
            {
                ops.push(InFlightOp {
                    verb: req.verb,
                    sources: req.sources.clone(),
                    destination: req.destination.clone(),
                });
            }
            for (req, _) in q.iter() {
                ops.push(InFlightOp {
                    verb: req.verb,
                    sources: req.sources.clone(),
                    destination: req.destination.clone(),
                });
            }
        }
        InFlightOpsSnapshot { ops }
    }

    /// Cancel the active operation and clear any queued pending operations (used on close/shutdown).
    pub fn request_cancel(&self) {
        self.cancel_requested.store(true, Ordering::Release);
        if let Ok(mut q) = self.pending_queue.lock() {
            for (_, ctrl) in q.drain(..) {
                ctrl.request_cancel();
            }
        }
        if let Some(ctrl) = self.active_transfer() {
            ctrl.set_queued_count(0);
            ctrl.request_cancel();
        }
    }

    /// Enqueue a file operation onto the sequential FIFO STA queue.
    /// Never rejects with `E_ABORT` while another operation is running.
    pub fn submit(
        &self,
        verb: WriteVerb,
        sources: Vec<WidePath>,
        destination: Option<WidePath>,
        rename_on_collision: bool,
        owner: HWND,
    ) -> Result<u64> {
        self.submit_with_password(verb, sources, destination, rename_on_collision, owner, None)
    }

    pub fn submit_with_password(
        &self,
        verb: WriteVerb,
        sources: Vec<WidePath>,
        destination: Option<WidePath>,
        rename_on_collision: bool,
        owner: HWND,
        password: Option<String>,
    ) -> Result<u64> {
        let ctrl = build_transfer_control(verb, &sources, destination.as_ref());
        let op_id = self.next_op_id.fetch_add(1, Ordering::Relaxed);
        let req = WriteRequest {
            operation_id: op_id,
            verb,
            sources,
            destination,
            rename_on_collision,
            owner_hwnd: owner.0 as isize,
            password,
        };
        let was_idle = {
            let mut q = self.pending_queue.lock().unwrap_or_else(|e| e.into_inner());
            let idle = !self.busy.swap(true, Ordering::AcqRel);
            if idle {
                self.cancel_requested.store(false, Ordering::Release);
                if let Ok(mut g) = self.active_transfer.lock() {
                    *g = Some(Arc::clone(&ctrl));
                }
            }
            q.push_back((req, ctrl));
            let queued = if idle { 0 } else { q.len() };
            if !idle && let Some(active) = self.active_transfer() {
                active.set_queued_count(queued);
            }
            idle
        };
        if was_idle {
            unsafe {
                let _ = PostThreadMessageW(self.sta_thread_id, WM_STA_WORK, WPARAM(0), LPARAM(0));
            }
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
                completed_pairs: Vec::new(),
                archive_password_needed: None,
                merged_into_existing: false,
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
            completed_pairs: Vec::new(),
            archive_password_needed: None,
            merged_into_existing: false,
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
                completed_pairs: Vec::new(),
                archive_password_needed: None,
                merged_into_existing: false,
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
        let (outcomes, affected_locations, err) = extract_archive_sta_with_password(
            archive_path,
            dest_dir,
            &inner_filter,
            req.password.as_deref(),
            owner,
            &ctrl,
        );
        let archive_password_needed = match err {
            Some(ArchiveError::PasswordRequired) => Some(false),
            Some(ArchiveError::WrongPassword) => Some(true),
            _ => None,
        };
        let error_message = err.map(|e| e.to_string());
        return WriteResult {
            operation_id: req.operation_id,
            verb: req.verb,
            outcomes,
            aborted: ctrl.is_cancelled(),
            affected_locations,
            error_message,
            completed_pairs: Vec::new(),
            archive_password_needed,
            merged_into_existing: false,
        };
    }

    if req.verb == WriteVerb::RestoreRecycle {
        let owner = HWND(req.owner_hwnd as *mut _);
        if let Some(ref ctrl) = transfer_control {
            if ctrl.is_cancelled() {
                cancel_requested.store(true, Ordering::Release);
            }
            ctrl.update_state(|s| {
                s.phase = TransferPhase::Transferring;
                s.files_total = req.sources.len().max(1) as u64;
                s.current_item = "Restoring items…".to_string();
            });
        }
        let (outcomes, affected_locations, error_message) =
            restore_recycle_items_sta(&req.sources, owner, cancel_requested);
        if let Some(ref ctrl) = transfer_control {
            ctrl.update_state(|s| {
                s.phase = TransferPhase::Done;
                s.files_done = s.files_total;
            });
        }
        return WriteResult {
            operation_id: req.operation_id,
            verb: req.verb,
            outcomes,
            aborted: cancel_requested.load(Ordering::Acquire)
                || transfer_control.as_ref().is_some_and(|c| c.is_cancelled()),
            affected_locations,
            error_message,
            completed_pairs: Vec::new(),
            archive_password_needed: None,
            merged_into_existing: false,
        };
    }

    if req.verb == WriteVerb::DeleteFromRecycle {
        let owner = HWND(req.owner_hwnd as *mut _);
        if let Some(ref ctrl) = transfer_control {
            if ctrl.is_cancelled() {
                cancel_requested.store(true, Ordering::Release);
            }
            ctrl.update_state(|s| {
                s.phase = TransferPhase::Transferring;
                s.files_total = req.sources.len().max(1) as u64;
                s.current_item = "Deleting from Recycle Bin…".to_string();
            });
        }
        let (outcomes, error_message) =
            delete_recycle_items_sta(&req.sources, owner, cancel_requested);
        if let Some(ref ctrl) = transfer_control {
            ctrl.update_state(|s| {
                s.phase = TransferPhase::Done;
                s.files_done = s.files_total;
            });
        }
        return WriteResult {
            operation_id: req.operation_id,
            verb: req.verb,
            outcomes,
            aborted: cancel_requested.load(Ordering::Acquire)
                || transfer_control.as_ref().is_some_and(|c| c.is_cancelled()),
            affected_locations: Vec::new(),
            error_message,
            completed_pairs: Vec::new(),
            archive_password_needed: None,
            merged_into_existing: false,
        };
    }

    if req.verb == WriteVerb::EmptyRecycleBin {
        let ctrl = transfer_control.unwrap_or_else(|| {
            TransferControl::new(req.verb, "Recycle Bin".to_string(), String::new())
        });
        if cancel_requested.load(Ordering::Acquire) {
            ctrl.request_cancel();
        }
        return execute_empty_recycle_bin(req, &ctrl);
    }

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

    if let Some(ref ctrl) = transfer_control {
        ctrl.update_state(|s| {
            s.phase = TransferPhase::Transferring;
            s.files_total = req.sources.len().max(1) as u64;
        });
    }

    let sink_impl = OpProgressSink::new(Arc::clone(cancel_requested), transfer_control.clone());
    let sink_obj = windows::core::ComObject::new(sink_impl);
    let sink_iface: IFileOperationProgressSink = sink_obj.to_interface();

    let run_res = unsafe { run_ifileop(req, &sink_iface) };
    if let Some(ref ctrl) = transfer_control {
        ctrl.update_state(|s| {
            s.phase = TransferPhase::Done;
        });
    }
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

    let completed_pairs: Vec<(WidePath, WidePath)> = outcomes
        .iter()
        .filter_map(|o| {
            if o.status == ItemStatus::Completed
                && !o.source.is_empty()
                && let Some(ref dst) = o.destination
                && !dst.is_empty()
            {
                Some((
                    WidePath::from_str_lossless(&o.source),
                    WidePath::from_str_lossless(dst),
                ))
            } else {
                None
            }
        })
        .collect();

    WriteResult {
        operation_id: req.operation_id,
        verb: req.verb,
        outcomes,
        aborted,
        affected_locations: affected,
        error_message,
        completed_pairs,
        archive_password_needed: None,
        merged_into_existing: false,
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

unsafe fn shell_item_from_path(path: &WidePath) -> Result<IShellItem> {
    if path.as_slice().len() >= 248 {
        let ext = path.to_extended_wide_z();
        if let Ok(item) = unsafe { SHCreateItemFromParsingName(PCWSTR(ext.as_ptr()), None) } {
            return Ok(item);
        }
        let plain = path.to_wide_z();
        unsafe { SHCreateItemFromParsingName(PCWSTR(plain.as_ptr()), None) }
    } else {
        let plain = path.to_wide_z();
        if let Ok(item) = unsafe { SHCreateItemFromParsingName(PCWSTR(plain.as_ptr()), None) } {
            return Ok(item);
        }
        let ext = path.to_extended_wide_z();
        unsafe { SHCreateItemFromParsingName(PCWSTR(ext.as_ptr()), None) }
    }
}

unsafe fn queue_items(op: &IFileOperation, req: &WriteRequest) -> Result<()> {
    let dest_item: Option<IShellItem> = match &req.destination {
        Some(dest) => Some(unsafe { shell_item_from_path(dest)? }),
        None => None,
    };

    for src in &req.sources {
        let src_item: IShellItem = unsafe { shell_item_from_path(src)? };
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

struct ElevatedComGuard(bool);
impl ElevatedComGuard {
    fn enter() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self(hr == S_OK || hr.0 == 1)
    }
}
impl Drop for ElevatedComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Execute a file operation through an elevated COM `IFileOperation` moniker
/// (`Elevation:Administrator!new:{3AD05575-8857-4850-9277-11B85BDB8E09}`) so UAC prompts
/// cleanly when retrying after `ERROR_ACCESS_DENIED` on protected directories.
///
/// For `Rename`, pass `sources = &[old_path]` and `dest = Some(&new_full_path)`.
/// For `NewFolder`, pass `dest = Some(&new_folder_full_path)`.
pub fn execute_elevated_file_op(
    owner: HWND,
    verb: ElevatedVerb,
    sources: &[WidePath],
    dest: Option<&WidePath>,
) -> std::result::Result<(), String> {
    let _com = ElevatedComGuard::enter();

    let mut bo = BIND_OPTS3::default();
    bo.Base.Base.cbStruct = std::mem::size_of::<BIND_OPTS3>() as u32;
    bo.Base.dwClassContext = CLSCTX_LOCAL_SERVER.0;
    bo.hwnd = owner;

    let op: IFileOperation = unsafe {
        CoGetObject(
            w!("Elevation:Administrator!new:{3AD05575-8857-4850-9277-11B85BDB8E09}"),
            Some(&bo.Base.Base as *const BIND_OPTS),
        )
    }
    .map_err(|e| {
        if e.code().0 == 0x8007_04C7u32 as i32 {
            "Administrator permission was cancelled.".to_string()
        } else {
            format!("Elevation failed: {}", e.message())
        }
    })?;

    unsafe {
        if !owner.0.is_null() {
            let _ = op.SetOwnerWindow(owner);
        }
        let flags = match verb {
            ElevatedVerb::Recycle => FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOFX_ADDUNDORECORD,
            ElevatedVerb::Delete => FOF_NOCONFIRMATION,
            ElevatedVerb::Copy
            | ElevatedVerb::Move
            | ElevatedVerb::Rename
            | ElevatedVerb::NewFolder => FOF_ALLOWUNDO,
        };
        op.SetOperationFlags(flags)
            .map_err(|e| format!("SetOperationFlags: {}", e.message()))?;

        match verb {
            ElevatedVerb::Copy | ElevatedVerb::Move => {
                let d_path = dest.ok_or_else(|| "Missing destination folder.".to_string())?;
                let d_item = shell_item_from_path(d_path).map_err(|e| {
                    format!("Destination '{}': {}", d_path.display_name(), e.message())
                })?;
                for src in sources {
                    let s_item = shell_item_from_path(src)
                        .map_err(|e| format!("Source '{}': {}", src.display_name(), e.message()))?;
                    if verb == ElevatedVerb::Copy {
                        op.CopyItem(&s_item, &d_item, PCWSTR::null(), None)
                            .map_err(|e| format!("CopyItem: {}", e.message()))?;
                    } else {
                        op.MoveItem(&s_item, &d_item, PCWSTR::null(), None)
                            .map_err(|e| format!("MoveItem: {}", e.message()))?;
                    }
                }
            }
            ElevatedVerb::Delete | ElevatedVerb::Recycle => {
                for src in sources {
                    let s_item = shell_item_from_path(src)
                        .map_err(|e| format!("Source '{}': {}", src.display_name(), e.message()))?;
                    op.DeleteItem(&s_item, None)
                        .map_err(|e| format!("DeleteItem: {}", e.message()))?;
                }
            }
            ElevatedVerb::Rename => {
                let src = sources
                    .first()
                    .ok_or_else(|| "Missing source item to rename.".to_string())?;
                let new_path = dest.ok_or_else(|| "Missing new name for rename.".to_string())?;
                let s_item = shell_item_from_path(src)
                    .map_err(|e| format!("Source '{}': {}", src.display_name(), e.message()))?;
                let mut new_name_z = new_path.file_name_u16().to_vec();
                new_name_z.push(0);
                op.RenameItem(&s_item, PCWSTR(new_name_z.as_ptr()), None)
                    .map_err(|e| format!("RenameItem: {}", e.message()))?;
            }
            ElevatedVerb::NewFolder => {
                let full_dir = dest.ok_or_else(|| "Missing new folder path.".to_string())?;
                let parent = full_dir
                    .parent()
                    .ok_or_else(|| "New folder path has no parent directory.".to_string())?;
                let p_item = shell_item_from_path(&parent)
                    .map_err(|e| format!("Parent '{}': {}", parent.display_name(), e.message()))?;
                let mut folder_name_z = full_dir.file_name_u16().to_vec();
                folder_name_z.push(0);
                op.NewItem(
                    &p_item,
                    FILE_ATTRIBUTE_DIRECTORY.0,
                    PCWSTR(folder_name_z.as_ptr()),
                    PCWSTR::null(),
                    None,
                )
                .map_err(|e| format!("NewItem: {}", e.message()))?;
            }
        }

        op.PerformOperations()
            .map_err(|e| format!("Elevated operation failed: {}", e.message()))?;
        if op.GetAnyOperationsAborted().is_ok_and(|b| b.as_bool()) {
            return Err("Operation was cancelled.".to_string());
        }
    }
    Ok(())
}

/// Removes the Recycle Bin entries one test operation created when dropped, so also after a failed
/// assertion. Touches only the exact paths the shell returned, and only while the `$I` record still
/// names the item this test deleted.
#[cfg(test)]
pub(crate) struct OwnBinItems(Vec<(WidePath, WidePath)>);

#[cfg(test)]
impl OwnBinItems {
    pub(crate) fn new(res: &WriteResult) -> Self {
        assert_eq!(res.verb, WriteVerb::Recycle);
        Self(res.completed_pairs.clone())
    }

    fn remove(original: &WidePath, bin_path: &WidePath) -> std::io::Result<()> {
        use crate::fs::recycle_bin::{companion_i_path, parse_recycle_i_file};
        use std::os::windows::fs::MetadataExt;
        let refuse = |why: &str| Err(std::io::Error::other(format!("{why}: {bin_path:?}")));
        let payload = std::path::PathBuf::from(bin_path.to_os_string());
        let in_bin = payload
            .components()
            .any(|c| c.as_os_str().eq_ignore_ascii_case("$Recycle.Bin"));
        let Some(record) = companion_i_path(bin_path).filter(|_| in_bin) else {
            return refuse("not a Recycle Bin path");
        };
        let record = std::path::PathBuf::from(record.to_os_string());
        let bytes = match std::fs::read(&record) {
            // The test already removed the entry through the app.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !payload.exists() => {
                return Ok(());
            }
            other => other?,
        };
        let same = parse_recycle_i_file(&bytes).is_some_and(|i| {
            normalize_conflict_path(&i.original_path) == normalize_conflict_path(original)
        });
        if !same {
            return refuse("the record names another item");
        }
        match std::fs::symlink_metadata(&payload) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
            Ok(m) => {
                const DIRECTORY: u32 = FILE_ATTRIBUTE_DIRECTORY.0;
                const REPARSE_POINT: u32 =
                    windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT.0;
                let attrs = m.file_attributes();
                if attrs & DIRECTORY == 0 {
                    std::fs::remove_file(&payload)?;
                } else if attrs & REPARSE_POINT != 0 {
                    // Removes the junction itself, never what it points at.
                    std::fs::remove_dir(&payload)?;
                } else {
                    std::fs::remove_dir_all(&payload)?;
                }
            }
        }
        std::fs::remove_file(&record)
    }
}

#[cfg(test)]
impl Drop for OwnBinItems {
    fn drop(&mut self) {
        for (original, bin_path) in &self.0 {
            if let Err(e) = Self::remove(original, bin_path) {
                eprintln!("test left a Recycle Bin entry behind: {e}");
                // Do not turn an earlier failure into an abort.
                assert!(thread::panicking(), "Recycle Bin cleanup failed: {e}");
            }
        }
    }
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
            password: None,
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
            password: None,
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
            completed_pairs: Vec::new(),
            archive_password_needed: None,
            merged_into_existing: false,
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

    #[test]
    fn fifo_queue_processes_multiple_back_to_back_submissions_in_order() {
        let root = std::env::temp_dir().join(format!("lc-ops-fifo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src = root.join("src");
        let dst1 = root.join("dst1");
        let dst2 = root.join("dst2");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst1).unwrap();
        std::fs::create_dir_all(&dst2).unwrap();

        let f1 = src.join("first.bin");
        let f2 = src.join("second.txt");
        std::fs::write(&f1, vec![7u8; 2 * 1024 * 1024]).unwrap();
        std::fs::write(&f2, b"second-payload").unwrap();

        let host = OpsStaHost::start();
        let id1 = host
            .submit(
                WriteVerb::Copy,
                vec![WidePath::from_os_str(f1.as_os_str())],
                Some(WidePath::from_os_str(dst1.as_os_str())),
                false,
                HWND::default(),
            )
            .expect("submit op 1");
        // Submit op 2 immediately while op 1 is still in flight — must queue, NOT return E_ABORT!
        let id2 = host
            .submit(
                WriteVerb::Copy,
                vec![WidePath::from_os_str(f2.as_os_str())],
                Some(WidePath::from_os_str(dst2.as_os_str())),
                false,
                HWND::default(),
            )
            .expect("submit op 2 into FIFO queue");

        let mut results = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(15);
        while results.len() < 2 && Instant::now() < deadline {
            if let Some(r) = host.pop_result() {
                results.push(r);
            } else {
                thread::sleep(Duration::from_millis(10));
            }
        }
        host.shutdown();

        assert_eq!(results.len(), 2);
        assert_eq!(results[0].operation_id, id1);
        assert_eq!(results[1].operation_id, id2);
        assert_eq!(results[0].summary_counts().0, 1);
        assert_eq!(results[1].summary_counts().0, 1);
        assert!(dst1.join("first.bin").exists());
        assert_eq!(
            std::fs::read(dst2.join("second.txt")).unwrap(),
            b"second-payload"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn in_flight_conflict_checks_allow_unrelated_ops_and_protect_conflicts() {
        let wp = |s: &str| WidePath::from_str_lossless(s);
        let snap = InFlightOpsSnapshot::from_ops(vec![InFlightOp {
            verb: WriteVerb::Move,
            sources: vec![wp(r"C:\Src\folder\big.iso")],
            destination: Some(wp(r"D:\Dest")),
        }]);

        // New folder / text file allowed in another tab AND beside unrelated items in destination dir.
        assert!(!snap.blocks_new_item_in_dir(&wp(r"C:\Other")));
        assert!(!snap.blocks_new_item_in_dir(&wp(r"D:\Dest")));
        assert!(!snap.conflicts_with_proposed_child(&wp(r"D:\Dest\New folder")));
        // Protected: proposed child matching planned transfer target or moving source.
        assert!(snap.conflicts_with_proposed_child(&wp(r"D:\Dest\big.iso")));
        assert!(snap.conflicts_with_proposed_child(&wp(r"C:\Src\folder\big.iso")));
        // Blocked: creating inside a folder being moved.
        assert!(snap.blocks_new_item_in_dir(&wp(r"C:\Src\folder\big.iso")));

        // Rename allowed for unrelated items in same dir or another tab.
        assert!(!snap.blocks_rename(
            &wp(r"C:\Src\folder\unrelated.txt"),
            Some(&wp(r"C:\Src\folder\renamed.txt"))
        ));
        assert!(!snap.blocks_rename(
            &wp(r"D:\Dest\existing.txt"),
            Some(&wp(r"D:\Dest\other.txt"))
        ));
        // Rename rejected for source, ancestor of source, destination dir, or ancestor of destination.
        assert!(snap.blocks_rename(&wp(r"C:\Src\folder\big.iso"), None));
        assert!(snap.blocks_rename(&wp(r"C:\Src\folder"), None));
        assert!(snap.blocks_rename(&wp(r"D:\Dest"), None));
        assert!(snap.blocks_rename(&wp(r"D:\Dest\existing.txt"), Some(&wp(r"D:\Dest\big.iso"))));

        // Selection checks: unrelated delete/cut/multi-rename allowed; overlapping blocked.
        assert!(!snap.blocks_selection(&[wp(r"C:\Other\a.txt")], true));
        assert!(snap.blocks_selection(&[wp(r"C:\Src\folder\big.iso")], true));
        assert!(snap.blocks_selection(&[wp(r"C:\Src\folder")], true));
        assert!(snap.blocks_selection(&[wp(r"D:\Dest")], true));

        // Recycle Bin Empty blocked while Recycle is in flight; unrelated Copy does not block Empty.
        let copy_snap = InFlightOpsSnapshot::from_ops(vec![InFlightOp {
            verb: WriteVerb::Copy,
            sources: vec![wp(r"C:\A\x.bin")],
            destination: Some(wp(r"D:\B")),
        }]);
        assert!(!copy_snap.blocks_recycle_bin_empty());
        let rec_snap = InFlightOpsSnapshot::from_ops(vec![InFlightOp {
            verb: WriteVerb::Recycle,
            sources: vec![wp(r"C:\A\old.txt")],
            destination: None,
        }]);
        assert!(rec_snap.blocks_recycle_bin_empty());
    }
}
