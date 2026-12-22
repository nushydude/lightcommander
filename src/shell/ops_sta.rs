use crate::fs::archive::{
    ArchiveError, ArchiveFormat, compress_to_archive_sta, extract_archive_sta_with_password,
};
use crate::fs::recycle_bin::{delete_recycle_items_sta, restore_recycle_items_sta};
use crate::model::location::WidePath;
use crate::model::undo::{check_redo_recycle, check_undo_new_file};
use crate::shell::batch_rename::execute_rename;
use crate::shell::file_ops::{
    FileIdentity, FileStamp, UndoRefusal, capture_file_identity, format_win32_error,
    recycle_bin_capacity, remove_created_folder,
};
pub use crate::shell::transfer::{
    ConflictPrompt, LockedFilePrompt, LockedFileResolution, TransferControl, WM_APP_OPS_CONFLICT,
    WM_APP_OPS_LOCKED,
};
use crate::shell::transfer::{
    TransferPhase, check_item_identity, execute_empty_recycle_bin, execute_exact_moves,
    execute_native_transfer, execute_permanent_delete, measure_size_no_follow,
    usable_identity_no_follow,
};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use windows::Win32::Foundation::{E_ABORT, HWND, LPARAM, S_OK, WPARAM};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, GetLongPathNameW};
use windows::Win32::System::Com::{
    BIND_OPTS, BIND_OPTS3, CLSCTX_ALL, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED,
    COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoGetObject, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::Threading::{GetCurrentThreadId, INFINITE};
use windows::Win32::UI::Shell::{
    COPYENGINE_E_RECYCLE_FORCE_NUKE, COPYENGINE_E_RECYCLE_SIZE_TOO_BIG,
    COPYENGINE_E_USER_CANCELLED, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI,
    FOF_RENAMEONCOLLISION, FOF_SILENT, FOF_WANTNUKEWARNING, FOFX_ADDUNDORECORD,
    FOFX_RECYCLEONDELETE, FileOperation, IFileOperation, IFileOperationProgressSink,
    IFileOperationProgressSink_Impl, IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
    TSF_DELETE_RECYCLE_IF_POSSIBLE,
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
    /// Give several items of one folder new names, all or none.
    Rename,
    /// Undo of a new folder: remove it while it is empty.
    RemoveFolder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemStatus {
    Completed,
    Skipped,
    Cancelled,
    Failed(i32),
    Unknown,
}

impl ItemStatus {
    /// Whether an item failed because Windows denied access, whatever the system language.
    /// Transfers report a plain Win32 code or an HRESULT, and the shell has codes of its own.
    pub fn is_access_denied(self) -> bool {
        use windows::Win32::Foundation::{E_ACCESSDENIED, ERROR_ACCESS_DENIED};
        use windows::Win32::UI::Shell::{
            COPYENGINE_E_ACCESS_DENIED_DEST, COPYENGINE_E_ACCESS_DENIED_SRC,
            COPYENGINE_E_REQUIRES_ELEVATION,
        };
        let Self::Failed(code) = self else {
            return false;
        };
        code == ERROR_ACCESS_DENIED.0 as i32
            || [
                E_ACCESSDENIED,
                COPYENGINE_E_ACCESS_DENIED_DEST,
                COPYENGINE_E_ACCESS_DENIED_SRC,
                COPYENGINE_E_REQUIRES_ELEVATION,
            ]
            .iter()
            .any(|hr| hr.0 == code)
    }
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
    /// For a permanent delete that was confirmed some time after the items were looked at: what
    /// each source was then. For Undo and Redo: what the history says it is. Anything else found in
    /// its place is kept.
    pub expected_ids: Option<Vec<Option<FileIdentity>>>,
    /// For Undo and Redo of a move: the exact path for each source. Nothing there is replaced.
    pub targets: Vec<WidePath>,
    pub check: StepCheck,
}

/// What the worker checks directly before it acts, besides `expected_ids`. The user may have changed
/// the files while the request waited.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepCheck {
    None,
    /// Undo or Redo: items that are gone or were replaced are left out of a rename, and a delete is
    /// only repeated where the Recycle Bin works.
    History,
    /// Undo of a new file: it must not have been edited since this.
    NewFile(Option<FileStamp>),
    /// The user chose the items before a dialog. If any is gone or was replaced, nothing is done.
    Chosen(ChosenItems),
}

type ItemIdentities = HashMap<WidePath, Option<FileIdentity>>;

/// What the items were that the user chose, read on a thread of its own while a dialog is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChosenItems(Arc<OnceLock<ItemIdentities>>);

impl ChosenItems {
    pub fn read(paths: Vec<WidePath>) -> Self {
        let items = Self(Arc::new(OnceLock::new()));
        let reader = items.clone();
        let read = move || {
            let ids = crate::crash::catch(|| {
                let id_of = |p: WidePath| (capture_file_identity(&p), p);
                paths
                    .into_iter()
                    .map(id_of)
                    .map(|(id, p)| (p, id))
                    .collect()
            });
            // Items without an identity are only checked for being there.
            let _ = reader.0.set(ids.unwrap_or_default());
        };
        let started = thread::Builder::new()
            .name("lc-chosen-items".into())
            .spawn(read);
        if started.is_err() {
            let _ = items.0.set(HashMap::new());
        }
        items
    }

    /// Waits until all items were read, so not for the UI thread. An offline share can take very
    /// long, so this ends with `None` when `is_cancelled` does.
    fn wait(&self, is_cancelled: &dyn Fn() -> bool) -> Option<&ItemIdentities> {
        loop {
            if let Some(ids) = self.0.get() {
                return Some(ids);
            }
            if is_cancelled() {
                return None;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(test)]
    pub fn identity(&self, path: &WidePath) -> Option<FileIdentity> {
        self.wait(&|| false)?.get(path).copied().flatten()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefusalReason {
    TooLarge,
    /// Part of a folder could not be read, so it may be too large.
    SizeUnknown,
    /// The bin is off or unknown for this drive, or the shell announced a permanent delete.
    NoBin,
}

/// An item that was left in place instead of being recycled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefusedItem {
    pub path: WidePath,
    pub reason: RefusalReason,
    pub identity: Option<FileIdentity>,
}

impl RefusedItem {
    fn new(path: &WidePath, reason: RefusalReason) -> Self {
        Self {
            path: path.clone(),
            reason,
            identity: usable_identity_no_follow(path),
        }
    }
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
    /// What each destination in `completed_pairs` is, where the operation looked. Can be empty.
    pub identities: Vec<Option<FileIdentity>>,
    pub archive_password_needed: Option<bool>,
    /// Sources that were not recycled and were left in place. The UI must ask before deleting them.
    pub recycle_vetoed: Vec<RefusedItem>,
    /// A transfer merged into a folder that already existed, even if it then failed or was
    /// cancelled. Undo history from before it is no longer safe to replay.
    pub merged_into_existing: bool,
    pub child_problems: ChildProblems,
    /// Why the worker did nothing at all, or undid everything it had done.
    pub refusal: Option<UndoRefusal>,
}

/// Something inside a copied or moved folder that failed or was skipped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildProblem {
    pub path: String,
    pub status: ItemStatus,
    /// Says more than the error code, when there is more to say.
    pub detail: Option<String>,
}

/// `outcomes` holds one entry per item the user selected, so failures inside folders are listed
/// here. Counts all of them but keeps only the first ones.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChildProblems {
    pub items: Vec<ChildProblem>,
    pub failed: usize,
    pub skipped: usize,
    /// The selected folders in which something was skipped, kept, or failed for another reason than
    /// denied access. An administrator retry works on whole folders, so it must leave these out.
    /// Complete for native transfers and permanent deletes, also when `items` is not. Never filled
    /// for Recycle, where the outcomes from the shell are all there is.
    pub not_for_retry: Vec<WidePath>,
}

impl ChildProblems {
    pub const MAX_ITEMS: usize = 200;

    pub fn total(&self) -> usize {
        self.failed + self.skipped
    }

    /// Ignores items that were completed or cancelled.
    pub fn add(&mut self, path: &WidePath, status: ItemStatus, detail: Option<String>) {
        match status {
            ItemStatus::Failed(_) => self.failed += 1,
            ItemStatus::Skipped => self.skipped += 1,
            _ => return,
        }
        if self.items.len() >= Self::MAX_ITEMS {
            // Skipping is usually the user's own choice, so failures take precedence.
            let skipped = |p: &ChildProblem| p.status == ItemStatus::Skipped;
            match self.items.iter().rposition(skipped) {
                Some(i) if status != ItemStatus::Skipped => _ = self.items.remove(i),
                _ => return,
            }
        }
        self.items.push(ChildProblem {
            path: path.to_string_lossy(),
            status,
            detail,
        });
    }

    /// One line per item, failures first. `None` when there was no problem.
    pub fn describe(&self) -> Option<String> {
        if self.total() == 0 {
            return None;
        }
        let counts: Vec<String> = [(self.failed, "failed"), (self.skipped, "skipped")]
            .iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, what)| format!("{n} {what}"))
            .collect();
        let mut lines = vec![format!("Inside folders: {}", counts.join(", "))];
        let mut items: Vec<&ChildProblem> = self.items.iter().collect();
        items.sort_by_key(|p| p.status == ItemStatus::Skipped);
        lines.extend(items.into_iter().map(|p| match p.status {
            ItemStatus::Failed(code) => {
                let why = p
                    .detail
                    .clone()
                    .unwrap_or_else(|| format_win32_error(code as u32));
                // Windows errors arrive as plain codes or wrapped in an HRESULT.
                let code = if (code as u32) >> 16 == 0x8007 {
                    format!("error {}", code & 0xFFFF)
                } else if code >= 0 {
                    format!("error {code}")
                } else {
                    format!("error 0x{code:08X}")
                };
                format!("{} — Failed ({code}): {why}", p.path)
            }
            _ => format!("{} — Skipped", p.path),
        }));
        if self.total() > self.items.len() {
            lines.push(format!("... and {} more", self.total() - self.items.len()));
        }
        Some(lines.join("\n"))
    }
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

/// The permanent-delete confirmation for items that were not recycled. It appears on its own some
/// time after the user's command, so it must name the items and default to No.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecycleVetoPrompt {
    pub body: String,
    /// The affected names when there are several.
    pub details: Option<String>,
    /// What the items were when they were refused, for `OpsStaHost::submit_confirmed_delete`.
    pub identities: Vec<Option<FileIdentity>>,
}

impl WriteResult {
    /// The question to ask about `recycle_vetoed`, or `None` when there is nothing to ask.
    pub fn recycle_veto_prompt(&self) -> Option<RecycleVetoPrompt> {
        const MAX_NAMES: usize = 50;
        let items = &self.recycle_vetoed;
        let first = items.first()?;
        let folder = first.path.parent();
        let same_folder = items.iter().all(|i| i.path.parent() == folder);
        let place = match &folder {
            Some(f) if same_folder => format!(" in \"{}\"", f.display_name()),
            _ => String::new(),
        };
        let one = items.len() == 1;
        let what = if one {
            format!("'{}'", first.path.display_name())
        } else {
            format!("{} items", items.len())
        };
        let same_reason = items.iter().all(|i| i.reason == first.reason);
        let mut body = match first.reason {
            _ if !same_reason => format!("{what}{place} were not moved to the Recycle Bin."),
            RefusalReason::TooLarge => format!(
                "{what}{place} {} too large for the Recycle Bin.",
                if one { "is" } else { "are" }
            ),
            RefusalReason::SizeUnknown => format!(
                "The size of {what}{place} could not be checked, so {} may not fit in the Recycle Bin.",
                if one { "it" } else { "they" }
            ),
            RefusalReason::NoBin => {
                format!("{what}{place} cannot be moved to the Recycle Bin.")
            }
        };
        let details = (!one).then(|| {
            let mut lines: Vec<String> = items
                .iter()
                .take(MAX_NAMES)
                .map(|i| {
                    let name = if same_folder {
                        i.path.display_name()
                    } else {
                        i.path.to_string_lossy()
                    };
                    match i.reason {
                        _ if same_reason => name,
                        RefusalReason::TooLarge => format!("{name} (too large)"),
                        RefusalReason::SizeUnknown => {
                            format!("{name} (size could not be checked)")
                        }
                        RefusalReason::NoBin => format!("{name} (cannot be recycled)"),
                    }
                })
                .collect();
            if items.len() > MAX_NAMES {
                lines.push(format!("and {} more", items.len() - MAX_NAMES));
            }
            lines.join("\n")
        });
        let (ok, skip, cancel, fail, unk) = self.summary_counts();
        if ok > 0 {
            body.push_str(&format!(" {ok} other item(s) were recycled."));
        }
        let other = (skip + cancel + fail + unk).saturating_sub(items.len());
        if other > 0 {
            body.push_str(&format!(
                " {other} other item(s) had problems; see Recent operations."
            ));
        }
        body.push_str(&format!(
            "\n\nPermanently delete {what} instead? This cannot be undone."
        ));
        Some(RecycleVetoPrompt {
            body,
            details,
            identities: items.iter().map(|i| i.identity).collect(),
        })
    }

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

/// Whether every file of a pasted cut was moved. Only then may its source be told so, because it can
/// delete its files after that, and only then is the cut on the clipboard used up.
pub fn should_acknowledge_ole_move(res: &WriteResult) -> bool {
    res.verb == WriteVerb::Move
        && !res.aborted
        && res.child_problems.total() == 0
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
    /// Path of the item whose delete `PreDeleteItem` refused in the current pass.
    vetoed: Mutex<Option<String>>,
}

#[cfg(test)]
thread_local! {
    /// Leaf names for which the shell is simulated to clear `TSF_DELETE_RECYCLE_IF_POSSIBLE`.
    static TEST_NOT_RECYCLABLE: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Without `TSF_DELETE_RECYCLE_IF_POSSIBLE` the shell deletes the item permanently. The flag does
/// not prove the opposite: it was also seen set for files larger than the bin, which is what
/// `refusal` is for.
fn is_permanent_delete(dwflags: u32) -> bool {
    dwflags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0
}

/// Why an item must not be recycled without asking, if anything.
fn refusal(size: Option<u64>, capacity: Option<u64>) -> Option<RefusalReason> {
    match (size, capacity) {
        (_, None) => Some(RefusalReason::NoBin),
        (None, _) => Some(RefusalReason::SizeUnknown),
        (Some(size), Some(capacity)) => (size > capacity).then_some(RefusalReason::TooLarge),
    }
}

/// Split `sources` into items to recycle and items that need the user's confirmation. If the user
/// cancels, everything is returned as recyclable; the operation then stops before it starts.
fn split_by_bin_fit(
    sources: &[WidePath],
    capacity_of: &dyn Fn(&WidePath) -> Option<u64>,
    on_item: &dyn Fn(&WidePath),
    cancelled: &dyn Fn() -> bool,
) -> (Vec<WidePath>, Vec<RefusedItem>) {
    let mut fits = Vec::with_capacity(sources.len());
    let mut refused = Vec::new();
    let mut known: Option<(WidePath, Option<u64>)> = None;
    for src in sources {
        on_item(src);
        // An item goes to the bin of the volume its folder is on. A link's own path would lead to
        // the volume it points at.
        let folder = src.parent().unwrap_or_else(|| src.clone());
        let capacity = match &known {
            Some((dir, capacity)) if *dir == folder => *capacity,
            _ => capacity_of(&folder),
        };
        known = Some((folder, capacity));
        let size = capacity.and_then(|cap| measure_size_no_follow(src, cap, cancelled));
        if cancelled() {
            return (sources.to_vec(), Vec::new());
        }
        match refusal(size, capacity) {
            None => fits.push(src.clone()),
            Some(reason) => refused.push(RefusedItem::new(src, reason)),
        }
    }
    (fits, refused)
}

fn is_cancel_hr(hr: HRESULT) -> bool {
    hr == E_ABORT || hr == COPYENGINE_E_USER_CANCELLED || hr.0 == 0x800704C7u32 as i32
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
            vetoed: Mutex::new(None),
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
        } else if is_cancel_hr(hr) {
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
        if is_cancel_hr(hrresult) {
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

    fn PreDeleteItem(&self, dwflags: u32, psiitem: Ref<'_, IShellItem>) -> Result<()> {
        if self.is_cancelled() {
            self.saw_aborted.store(true, Ordering::Release);
            return Err(windows::core::Error::from(E_ABORT));
        }
        #[cfg(test)]
        let dwflags = {
            let name = shell_item_path_or_name(&psiitem);
            let leaf = name.rsplit('\\').next().unwrap_or_default();
            if TEST_NOT_RECYCLABLE.with(|l| l.borrow().iter().any(|n| n == leaf)) {
                dwflags & !(TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32)
            } else {
                dwflags
            }
        };
        if is_permanent_delete(dwflags) {
            // An error here also cancels every later item in this IFileOperation; the caller
            // resubmits those.
            *self.vetoed.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(shell_item_path_or_name(&psiitem));
            return Err(windows::core::Error::from(COPYENGINE_E_RECYCLE_FORCE_NUKE));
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
    ops: Vec<Arc<IndexedOp>>,
}

/// An operation with the paths it uses, ready for comparing. An operation never changes once it is
/// submitted, so the sets are made once, when they are first needed, and go when it is finished.
#[derive(Debug)]
struct IndexedOp {
    op: InFlightOp,
    in_use: OnceLock<ConflictPathSet>,
    changing: OnceLock<ConflictPathSet>,
}

impl IndexedOp {
    fn new(op: InFlightOp) -> Self {
        Self {
            op,
            in_use: OnceLock::new(),
            changing: OnceLock::new(),
        }
    }

    /// The paths that must not overlap an item that is to be moved, renamed or deleted
    /// (`is_mutating`) or only read.
    fn paths(&self, is_mutating: bool) -> &ConflictPathSet {
        let cell = if is_mutating {
            &self.in_use
        } else {
            &self.changing
        };
        cell.get_or_init(|| {
            let InFlightOp {
                verb,
                sources,
                destination,
            } = &self.op;
            let mut set = ConflictPathSet::default();
            if is_mutating || is_source_mutating_verb(*verb) {
                let mut last = None;
                for src in sources {
                    let name = src.file_name_u16();
                    let dir = &src.as_slice()[..src.as_slice().len() - name.len()];
                    let dir = dir.strip_suffix(&[b'\\' as u16]).unwrap_or(dir);
                    if !set.insert_item(&mut last, dir, name) {
                        set.insert_path(normalize_conflict_path(src));
                    }
                }
            }
            let Some(dest) = destination else {
                return set;
            };
            if is_mutating {
                set.insert_container(&normalize_conflict_path(dest));
                if matches!(verb, WriteVerb::Copy | WriteVerb::Move) {
                    let mut last = None;
                    for name in sources.iter().map(|src| src.file_name_u16()) {
                        if !set.insert_item(&mut last, dest.as_slice(), name) {
                            set.insert_path(normalize_conflict_path(&dest.join_child(name)));
                        }
                    }
                } else {
                    set.insert_path(normalize_conflict_path(dest));
                }
            } else if matches!(verb, WriteVerb::CompressZip | WriteVerb::Compress7z) {
                set.insert_path(normalize_conflict_path(dest));
            }
            set
        })
    }
}

pub(crate) fn normalize_conflict_path(path: &WidePath) -> String {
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

/// Like `normalize_conflict_path`, but with short (8.3) names such as `RUNNER~1` written out, as the
/// shell reports them. Links are not followed. Reads the disk. `None` if the path cannot be read.
fn normalize_long_path(path: &WidePath) -> Option<String> {
    let path_z = path.to_extended_wide_z();
    let mut buf = vec![0u16; path_z.len() + 260];
    loop {
        let len = unsafe { GetLongPathNameW(PCWSTR(path_z.as_ptr()), Some(&mut buf)) } as usize;
        if len == 0 {
            return None;
        }
        if len < buf.len() {
            let long = WidePath::from_slice(&buf[..len]);
            return Some(normalize_conflict_path(&long));
        }
        buf.resize(len + 1, 0);
    }
}

/// Index of the source that is, or contains, the item that the shell reported.
fn position_of_reported(sources: &[WidePath], reported: &str) -> Option<usize> {
    let reported = normalize_conflict_path(&WidePath::from_str_lossless(reported));
    let holds = |norm: &str| is_same_or_ancestor_norm(norm, &reported);
    sources
        .iter()
        .position(|s| holds(&normalize_conflict_path(s)))
        .or_else(|| {
            sources
                .iter()
                .position(|s| normalize_long_path(s).is_some_and(|norm| holds(&norm)))
        })
}

/// O(depth) ancestor-indexed path set so `blocks_selection` runs in O((M + N) * depth) instead
/// of O(M * N) when checking large selections against large in-flight batches.
#[derive(Debug, Default)]
struct ConflictPathSet {
    exact: std::collections::HashSet<String>,
    ancestors: std::collections::HashSet<String>,
}

impl ConflictPathSet {
    fn insert_path(&mut self, norm: String) {
        if norm.is_empty() {
            return;
        }
        Self::for_each_proper_ancestor(&norm, |anc| {
            self.ancestors.insert(anc.to_string());
        });
        self.exact.insert(norm);
    }

    /// A folder that receives items. It and the folders above it are in use, but not what is in it.
    fn insert_container(&mut self, norm: &str) {
        if norm.is_empty() {
            return;
        }
        Self::for_each_proper_ancestor(norm, |anc| {
            self.ancestors.insert(anc.to_string());
        });
        self.ancestors.insert(norm.to_string());
    }

    /// Add item `name` of folder `dir`. Most follow one of the same folder, `last`, whose text is
    /// then made only once. Does nothing for paths with rules of their own, and returns `false`.
    fn insert_item<'a>(
        &mut self,
        last: &mut Option<(&'a [u16], String)>,
        dir: &'a [u16],
        name: &[u16],
    ) -> bool {
        let slashes = [b'\\' as u16, b'/' as u16];
        // Not for drives and the first part of a network path.
        if dir.len() <= 8
            || dir.last().is_some_and(|c| slashes.contains(c))
            || name.is_empty()
            || name.iter().any(|c| slashes.contains(c))
        {
            return false;
        }
        if last.as_ref().is_none_or(|(last_dir, _)| *last_dir != dir) {
            let norm = normalize_conflict_path(&WidePath::from_slice(dir));
            self.insert_container(&norm);
            *last = Some((dir, norm));
        }
        if let Some((_, norm)) = last {
            let mut path = String::with_capacity(norm.len() + 1 + name.len());
            path.push_str(norm);
            push_conflict_name(&mut path, name);
            self.exact.insert(path);
        }
        true
    }

    /// Whether `dir` or a folder above it is in the set, and with it everything in `dir`.
    fn has_folder(&self, dir: &str) -> bool {
        let mut hit = self.exact.contains(dir);
        Self::for_each_proper_ancestor(dir, |anc| hit = hit || self.exact.contains(anc));
        hit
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

/// Append a name, or a path below the folder in `path`, as `normalize_conflict_path` writes it.
fn push_conflict_name(path: &mut String, name: &[u16]) {
    if !path.ends_with('\\') {
        path.push('\\');
    }
    if name.iter().all(|&c| c < 128) {
        path.extend(name.iter().map(|&c| (c as u8).to_ascii_lowercase() as char));
    } else {
        path.push_str(&String::from_utf16_lossy(name).to_lowercase());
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
            | WriteVerb::Rename
            | WriteVerb::RemoveFolder
    )
}

impl InFlightOpsSnapshot {
    #[cfg(test)]
    pub fn from_ops(ops: Vec<InFlightOp>) -> Self {
        let ops = ops.into_iter().map(|op| Arc::new(IndexedOp::new(op)));
        Self { ops: ops.collect() }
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
        self.ops
            .iter()
            .filter(|op| is_source_mutating_verb(op.op.verb))
            .any(|op| op.paths(false).has_folder(&dir_n))
    }

    /// Protects pending transfer targets and active sources when committing a specific child path
    /// (e.g. a newly created folder/file name or rename destination).
    pub fn conflicts_with_proposed_child(&self, proposed_path: &WidePath) -> bool {
        if self.ops.is_empty() {
            return false;
        }
        let prop_n = normalize_conflict_path(proposed_path);
        for IndexedOp { op, .. } in self.ops.iter().map(|op| &**op) {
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
        if self.ops.iter().any(|op| op.paths(true).overlaps(&tgt_n)) {
            return true;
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
        sources.iter().any(|src| {
            let src_n = normalize_conflict_path(src);
            let mut ops = self.ops.iter();
            ops.any(|op| op.paths(is_mutating_source).overlaps(&src_n))
        })
    }

    /// `blocks_selection` for items of one folder, given as their paths below `dir`. Usually no
    /// operation uses anything in the folder, and then the items are not looked at.
    pub fn blocks_items_in<'a>(
        &self,
        dir: &WidePath,
        mut items: impl Iterator<Item = &'a [u16]>,
        is_mutating_source: bool,
    ) -> bool {
        let dir_n = normalize_conflict_path(dir);
        let mut inside = Vec::new();
        for op in &self.ops {
            let paths = op.paths(is_mutating_source);
            if paths.has_folder(&dir_n) {
                return items.next().is_some();
            }
            // The folders above every path in the set are in it too.
            if paths.ancestors.contains(&dir_n) {
                inside.push(paths);
            }
        }
        if inside.is_empty() {
            return false;
        }
        let mut path = dir_n;
        let dir_len = path.len();
        items.any(|item| {
            path.truncate(dir_len);
            push_conflict_name(&mut path, item);
            inside.iter().any(|paths| paths.overlaps(&path))
        })
    }

    /// Empty Recycle Bin is blocked while any Recycle Bin operation is in flight so it
    /// never deletes newly recycled items outside the confirmed scope.
    pub fn blocks_recycle_bin_empty(&self) -> bool {
        self.ops.iter().any(|op| {
            matches!(
                op.op.verb,
                WriteVerb::Recycle
                    | WriteVerb::RestoreRecycle
                    | WriteVerb::DeleteFromRecycle
                    | WriteVerb::EmptyRecycleBin
            )
        })
    }

    /// Whether any items of the Recycle Bin can be blocked at all.
    pub fn uses_recycle_items(&self) -> bool {
        self.ops.iter().any(|op| {
            matches!(
                op.op.verb,
                WriteVerb::RestoreRecycle
                    | WriteVerb::DeleteFromRecycle
                    | WriteVerb::EmptyRecycleBin
            )
        })
    }

    /// Restore/Delete specific Recycle Bin items is blocked if EmptyRecycleBin is running
    /// or if any of those items are already in flight.
    pub fn blocks_recycle_items(&self, items: &[WidePath]) -> bool {
        let using = |verb| self.ops.iter().filter(move |op| op.op.verb == verb);
        if using(WriteVerb::EmptyRecycleBin).next().is_some() {
            return true;
        }
        let sets: Vec<_> = using(WriteVerb::RestoreRecycle)
            .chain(using(WriteVerb::DeleteFromRecycle))
            .map(|op| op.paths(false))
            .collect();
        !sets.is_empty()
            && items.iter().any(|item| {
                let item_n = normalize_conflict_path(item);
                sets.iter().any(|set| set.exact.contains(&item_n))
            })
    }
}

impl From<&WriteRequest> for InFlightOp {
    fn from(req: &WriteRequest) -> Self {
        // An exact move or a rename leaves one set of paths and takes the other, so both are in use. It has no
        // destination folder that receives items under their own names.
        let exact = !req.targets.is_empty();
        Self {
            verb: req.verb,
            sources: req.sources.iter().chain(&req.targets).cloned().collect(),
            destination: req.destination.clone().filter(|_| !exact),
        }
    }
}

type QueuedWrite = (WriteRequest, Arc<TransferControl>, Arc<IndexedOp>);

pub struct OpsStaHost {
    sta_thread_id: u32,
    next_op_id: AtomicU64,
    busy: Arc<AtomicBool>,
    cancel_requested: Arc<AtomicBool>,
    pending_queue: Arc<Mutex<VecDeque<QueuedWrite>>>,
    active_transfer: Arc<Mutex<Option<Arc<TransferControl>>>>,
    active_op: Arc<Mutex<Option<Arc<IndexedOp>>>>,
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
        let active_op: Arc<Mutex<Option<Arc<IndexedOp>>>> = Arc::new(Mutex::new(None));
        let results_queue = Arc::new(Mutex::new(VecDeque::new()));
        let exited = Arc::new((Mutex::new(false), Condvar::new()));

        let (tx, rx) = std::sync::mpsc::channel::<u32>();
        let b_c = Arc::clone(&busy);
        let c_c = Arc::clone(&cancel_requested);
        let p_c = Arc::clone(&pending_queue);
        let t_c = Arc::clone(&active_transfer);
        let req_c = Arc::clone(&active_op);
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
                                    if let Some((_, ref ctrl, ref op)) = item {
                                        ctrl.set_queued_count(rem);
                                        if let Ok(mut g) = t_c.lock() {
                                            *g = Some(Arc::clone(ctrl));
                                        }
                                        if let Ok(mut g) = req_c.lock() {
                                            *g = Some(Arc::clone(op));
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
                                let Some((req, ctrl, _)) = next_item else {
                                    break;
                                };
                                let res = crate::crash::catch(|| {
                                    #[cfg(test)]
                                    assert!(
                                        req.password.as_deref() != Some("test panic"),
                                        "test panic in a file operation"
                                    );
                                    execute_on_sta_with_control(&req, &c_c, Some(ctrl))
                                })
                                .unwrap_or_else(|| unknown_outcome(&req));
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
            active_op,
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
    /// Locks `pending_queue` before `active_op` (matching the STA handoff lock order) so an
    /// operation transitioning from queued -> active is never missed.
    pub fn in_flight_snapshot(&self) -> InFlightOpsSnapshot {
        if !self.is_busy() {
            return InFlightOpsSnapshot::default();
        }
        let mut ops = Vec::new();
        if let Ok(q) = self.pending_queue.lock() {
            if let Ok(g) = self.active_op.lock()
                && let Some(ref op) = *g
            {
                ops.push(Arc::clone(op));
            }
            ops.extend(q.iter().map(|(_, _, op)| Arc::clone(op)));
        }
        InFlightOpsSnapshot { ops }
    }

    /// Cancel the active operation and clear any queued pending operations (used on close/shutdown).
    pub fn request_cancel(&self) {
        self.cancel_requested.store(true, Ordering::Release);
        if let Ok(mut q) = self.pending_queue.lock() {
            for (_, ctrl, _) in q.drain(..) {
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

    /// Copy or move items that the user chose before a dialog. See `StepCheck::Chosen`.
    pub fn submit_chosen(
        &self,
        verb: WriteVerb,
        sources: Vec<WidePath>,
        destination: WidePath,
        rename_on_collision: bool,
        items: ChosenItems,
        owner: HWND,
    ) -> Result<u64> {
        self.enqueue(WriteRequest {
            operation_id: 0,
            verb,
            sources,
            destination: Some(destination),
            rename_on_collision,
            owner_hwnd: owner.0 as isize,
            password: None,
            expected_ids: None,
            targets: Vec::new(),
            check: StepCheck::Chosen(items),
        })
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
        self.enqueue(WriteRequest {
            operation_id: 0,
            verb,
            sources,
            destination,
            rename_on_collision,
            owner_hwnd: owner.0 as isize,
            password,
            expected_ids: None,
            targets: Vec::new(),
            check: StepCheck::None,
        })
    }

    /// Permanently delete refused items after the user agreed, keeping any that were replaced by
    /// something else while the question was open. `identities` is in the order of `sources`.
    pub fn submit_confirmed_delete(
        &self,
        sources: Vec<WidePath>,
        identities: Vec<Option<FileIdentity>>,
        owner: HWND,
    ) -> Result<u64> {
        self.enqueue(WriteRequest {
            operation_id: 0,
            verb: WriteVerb::PermanentDelete,
            sources,
            destination: None,
            rename_on_collision: false,
            owner_hwnd: owner.0 as isize,
            password: None,
            expected_ids: Some(identities),
            targets: Vec::new(),
            check: StepCheck::None,
        })
    }

    /// Move each source to the exact target at the same position, for Undo and Redo. Items that are
    /// no longer what `identities` says stay where they are, and nothing at a target is replaced.
    pub fn submit_exact_moves(
        &self,
        sources: Vec<WidePath>,
        targets: Vec<WidePath>,
        identities: Vec<Option<FileIdentity>>,
        owner: HWND,
    ) -> Result<u64> {
        debug_assert!(sources.len() == targets.len() && sources.len() == identities.len());
        self.enqueue(WriteRequest {
            operation_id: 0,
            verb: WriteVerb::Move,
            destination: targets.first().and_then(|t| t.parent()),
            sources,
            rename_on_collision: false,
            owner_hwnd: owner.0 as isize,
            password: None,
            expected_ids: Some(identities),
            targets,
            check: StepCheck::History,
        })
    }

    /// Recycle items again, for Redo. Items that are no longer what `identities` says are kept.
    pub fn submit_redo_recycle(
        &self,
        sources: Vec<WidePath>,
        identities: Vec<Option<FileIdentity>>,
        owner: HWND,
    ) -> Result<u64> {
        self.enqueue(WriteRequest {
            operation_id: 0,
            verb: WriteVerb::Recycle,
            sources,
            destination: None,
            rename_on_collision: false,
            owner_hwnd: owner.0 as isize,
            password: None,
            expected_ids: Some(identities),
            targets: Vec::new(),
            check: StepCheck::History,
        })
    }

    /// Rename each source to the target at the same position. All are in one folder.
    pub fn submit_rename(
        &self,
        sources: Vec<WidePath>,
        targets: Vec<WidePath>,
        identities: Option<Vec<Option<FileIdentity>>>,
        check: StepCheck,
        owner: HWND,
    ) -> Result<u64> {
        debug_assert!(sources.len() == targets.len());
        self.enqueue(WriteRequest {
            operation_id: 0,
            verb: WriteVerb::Rename,
            sources,
            destination: None,
            rename_on_collision: false,
            owner_hwnd: owner.0 as isize,
            password: None,
            expected_ids: identities,
            targets,
            check,
        })
    }

    /// Undo the creation of one folder (`WriteVerb::RemoveFolder` with its identity) or file
    /// (`WriteVerb::Recycle` with its stamp in `check`).
    pub fn submit_undo_creation(
        &self,
        verb: WriteVerb,
        sources: Vec<WidePath>,
        identity: Option<FileIdentity>,
        check: StepCheck,
        owner: HWND,
    ) -> Result<u64> {
        self.enqueue(WriteRequest {
            operation_id: 0,
            verb,
            sources,
            destination: None,
            rename_on_collision: false,
            owner_hwnd: owner.0 as isize,
            password: None,
            expected_ids: (verb == WriteVerb::RemoveFolder).then(|| vec![identity]),
            targets: Vec::new(),
            check,
        })
    }

    fn enqueue(&self, mut req: WriteRequest) -> Result<u64> {
        let ctrl = build_transfer_control(req.verb, &req.sources, req.destination.as_ref());
        let op_id = self.next_op_id.fetch_add(1, Ordering::Relaxed);
        req.operation_id = op_id;
        let op = Arc::new(IndexedOp::new((&req).into()));
        let was_idle = {
            let mut q = self.pending_queue.lock().unwrap_or_else(|e| e.into_inner());
            let idle = !self.busy.swap(true, Ordering::AcqRel);
            if idle {
                self.cancel_requested.store(false, Ordering::Release);
                if let Ok(mut g) = self.active_transfer.lock() {
                    *g = Some(Arc::clone(&ctrl));
                }
            }
            q.push_back((req, ctrl, op));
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

    /// ID of the operation that was submitted last, or 0. Later ones get higher IDs.
    pub fn last_operation_id(&self) -> u64 {
        self.next_op_id.load(Ordering::Relaxed) - 1
    }

    /// Whether a finished operation has not been handled with `pop_result` yet.
    pub fn has_results(&self) -> bool {
        self.results_queue.lock().is_ok_and(|q| !q.is_empty())
    }

    /// Report a result as the worker does.
    #[cfg(test)]
    pub fn push_result(&self, res: WriteResult) {
        self.results_queue.lock().unwrap().push_back(res);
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

/// The result of an operation that panicked. Any part of it may have been done, so no item is
/// reported as completed, failed or untouched.
fn unknown_outcome(req: &WriteRequest) -> WriteResult {
    let mut affected_locations: Vec<WidePath> = Vec::new();
    let parents = req.sources.iter().filter_map(|s| s.parent());
    for dir in parents.chain(req.destination.clone()) {
        if !affected_locations.contains(&dir) {
            affected_locations.push(dir);
        }
    }
    let mut items: Vec<String> = req.sources.iter().map(|s| s.to_string_lossy()).collect();
    if items.is_empty() {
        items.push("Recycle Bin".to_string());
    }
    WriteResult {
        operation_id: req.operation_id,
        verb: req.verb,
        outcomes: items
            .into_iter()
            .map(|source| ItemOutcome {
                source,
                destination: None,
                status: ItemStatus::Unknown,
            })
            .collect(),
        aborted: false,
        affected_locations,
        error_message: Some(
            "The operation stopped after an unexpected error. Some items may already have been \
             changed, so check them before you try again."
                .to_string(),
        ),
        completed_pairs: Vec::new(),
        archive_password_needed: None,
        recycle_vetoed: Vec::new(),
        // It may have merged, and then older undo steps are not safe to replay.
        merged_into_existing: matches!(req.verb, WriteVerb::Copy | WriteVerb::Move)
            && req.targets.is_empty(),
        child_problems: ChildProblems::default(),
        identities: Vec::new(),
        refusal: None,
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
    if let StepCheck::Chosen(items) = &req.check {
        let is_cancelled = || {
            cancel_requested.load(Ordering::Acquire)
                || transfer_control.as_ref().is_some_and(|c| c.is_cancelled())
        };
        let not_started = |status, refusal| WriteResult {
            operation_id: req.operation_id,
            verb: req.verb,
            outcomes: untouched(req, status),
            aborted: status == ItemStatus::Cancelled,
            affected_locations: Vec::new(),
            error_message: None,
            completed_pairs: Vec::new(),
            identities: Vec::new(),
            archive_password_needed: None,
            recycle_vetoed: Vec::new(),
            merged_into_existing: false,
            child_problems: ChildProblems::default(),
            refusal,
        };
        let Some(chosen) = items.wait(&is_cancelled) else {
            return not_started(ItemStatus::Cancelled, None);
        };
        if let Err(refusal) = check_chosen(req, chosen, &is_cancelled) {
            return not_started(ItemStatus::Skipped, Some(refusal));
        }
        // Each item is checked again directly before it is touched.
        let id_of = |p| chosen.get(p).copied().flatten();
        let ids = req.sources.iter().map(id_of).collect();
        let req = WriteRequest {
            expected_ids: Some(ids),
            check: StepCheck::None,
            ..req.clone()
        };
        return execute_on_sta_with_control(&req, cancel_requested, transfer_control);
    }
    // The others log each item where they act on it.
    #[cfg(test)]
    if !matches!(
        req.verb,
        WriteVerb::Rename | WriteVerb::RemoveFolder | WriteVerb::Recycle
    ) {
        for src in &req.sources {
            crate::shell::file_ops::log_action("start", src);
        }
    }
    if matches!(req.verb, WriteVerb::Rename | WriteVerb::RemoveFolder) {
        let ctrl = transfer_control
            .unwrap_or_else(|| TransferControl::new(req.verb, String::new(), String::new()));
        if cancel_requested.load(Ordering::Acquire) {
            ctrl.request_cancel();
        }
        return if req.verb == WriteVerb::Rename {
            execute_rename(req, &ctrl)
        } else {
            execute_remove_folder(req, &ctrl)
        };
    }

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
        return if req.targets.is_empty() {
            let mut res = execute_native_transfer(req, &ctrl);
            if req.verb == WriteVerb::Move {
                // For Undo.
                let moved = res.completed_pairs.iter();
                res.identities = moved.map(|(_, to)| capture_file_identity(to)).collect();
            }
            res
        } else {
            execute_exact_moves(req, &ctrl)
        };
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
                recycle_vetoed: Vec::new(),
                merged_into_existing: false,
                child_problems: ChildProblems::default(),
                identities: Vec::new(),
                refusal: None,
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
            recycle_vetoed: Vec::new(),
            merged_into_existing: false,
            child_problems: ChildProblems::default(),
            identities: Vec::new(),
            refusal: None,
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
                recycle_vetoed: Vec::new(),
                merged_into_existing: false,
                child_problems: ChildProblems::default(),
                identities: Vec::new(),
                refusal: None,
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
            recycle_vetoed: Vec::new(),
            merged_into_existing: false,
            child_problems: ChildProblems::default(),
            identities: Vec::new(),
            refusal: None,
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
        // Restoring keeps the identity. It is read before that, because the shell may put the item
        // under another name if its place is taken.
        let before: std::collections::HashMap<String, Option<FileIdentity>> = req
            .sources
            .iter()
            .map(|p| (normalize_conflict_path(p), usable_identity_no_follow(p)))
            .collect();
        let (outcomes, affected_locations, error_message) =
            restore_recycle_items_sta(&req.sources, owner, cancel_requested);
        let completed_pairs = completed_pairs(&outcomes);
        let identities = completed_pairs
            .iter()
            .map(|(bin, _)| before.get(&normalize_conflict_path(bin)).copied().flatten())
            .collect();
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
            completed_pairs,
            archive_password_needed: None,
            recycle_vetoed: Vec::new(),
            merged_into_existing: false,
            child_problems: ChildProblems::default(),
            identities,
            refusal: None,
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
            recycle_vetoed: Vec::new(),
            merged_into_existing: false,
            child_problems: ChildProblems::default(),
            identities: Vec::new(),
            refusal: None,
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

    let mut aborted = false;
    let mut error_message = None;
    let set_progress = |phase: TransferPhase, item: String| {
        if let Some(ref ctrl) = transfer_control {
            ctrl.update_state(|s| {
                s.phase = phase;
                s.current_item = item;
            });
        }
    };
    let (mut sources, mut refused) = split_by_bin_fit(
        &req.sources,
        &recycle_bin_capacity,
        &|src| set_progress(TransferPhase::Scanning, src.display_name()),
        &|| sink_obj.is_cancelled(),
    );
    set_progress(TransferPhase::Transferring, String::new());
    // After measuring, which can take long for large folders.
    let mut unexpected = leave_out_unexpected(req, &mut sources, &mut refused);
    let refusal = match (&req.check, req.sources.first()) {
        (StepCheck::NewFile(stamp), Some(file)) => check_undo_new_file(file, *stamp).err(),
        (StepCheck::History, _) => check_redo_recycle(&req.sources).err(),
        _ => None,
    };
    for item in &mut refused {
        if let Some(expected) = expected_identity(req, &item.path) {
            item.identity = expected;
        }
    }
    if refusal.is_some() {
        sources.clear();
        refused.clear();
        unexpected = untouched(req, ItemStatus::Skipped);
    }
    let mut recycle_vetoed = refused.clone();
    let reported = || sink_obj.outcomes.lock().map_or(0, |g| g.len());
    let mut next = 0usize;
    // One pass normally covers everything. After a veto, restart with small passes that grow
    // again, so neither a single veto nor a fully vetoed selection becomes quadratic.
    let mut pass_len = sources.len();
    while next < sources.len() {
        let end = next.saturating_add(pass_len).min(sources.len());
        let reported_before = reported();
        let run_res = unsafe { run_ifileop(req, &sources[next..end], &sink_iface) };
        let vetoed = sink_obj
            .vetoed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(vetoed) = vetoed {
            let Some(off) = position_of_reported(&sources[next..end], &vetoed) else {
                // Never offer to destroy an item we cannot match to the user's selection.
                error_message = Some(format!("'{vetoed}' cannot be moved to the Recycle Bin."));
                break;
            };
            let mut item = RefusedItem::new(&sources[next + off], RefusalReason::NoBin);
            if let Some(expected) = expected_identity(req, &item.path) {
                item.identity = expected;
            }
            recycle_vetoed.push(item);
            next += off + 1;
            pass_len = 1;
        } else {
            match run_res {
                // Also reported when an item was merely skipped or failed. Only items that were
                // never tried mean that the shell stopped.
                Ok(true) if reported() - reported_before < end - next => {
                    aborted = true;
                    break;
                }
                Ok(_) => {}
                Err(e) if is_cancel_hr(e.code()) => {
                    aborted = true;
                    error_message = Some(e.message());
                    break;
                }
                Err(e) => {
                    error_message.get_or_insert(e.message());
                }
            }
            next = end;
            pass_len = pass_len.saturating_mul(2);
        }
        if sink_obj.saw_aborted.load(Ordering::Acquire) || sink_obj.is_cancelled() {
            aborted |= next < sources.len();
            break;
        }
    }
    if sink_obj.saw_aborted.load(Ordering::Acquire) {
        aborted = true;
        // The user cancelled, so do not follow up with a permanent-delete question.
        recycle_vetoed.clear();
    }
    if let Some(ref ctrl) = transfer_control {
        ctrl.update_state(|s| {
            s.phase = TransferPhase::Done;
        });
    }
    // Reconcile any sources that never received a post-callback when aborted/failed
    let mut outcomes = sink_obj
        .outcomes
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    let missing = sources.len().saturating_sub(outcomes.len());
    if missing > 0 {
        let seen: std::collections::HashSet<String> = outcomes
            .iter()
            .map(|o| normalize_conflict_path(&WidePath::from_str_lossless(&o.source)))
            .collect();
        let unseen = sources
            .iter()
            .filter(|s| !seen.contains(&normalize_conflict_path(s)));
        // The shell may spell a path differently, so never add more than are missing.
        outcomes.extend(unseen.take(missing).map(|s| ItemOutcome {
            source: s.to_string_lossy(),
            destination: None,
            status: if aborted {
                ItemStatus::Cancelled
            } else if error_message.is_some() {
                ItemStatus::Unknown
            } else {
                ItemStatus::Skipped
            },
        }));
    }
    outcomes.extend(unexpected);
    outcomes.extend(refused.into_iter().map(|item| ItemOutcome {
        source: item.path.to_string_lossy(),
        destination: None,
        status: ItemStatus::Failed(match item.reason {
            RefusalReason::TooLarge => COPYENGINE_E_RECYCLE_SIZE_TOO_BIG.0,
            _ => COPYENGINE_E_RECYCLE_FORCE_NUKE.0,
        }),
    }));

    let completed_pairs = completed_pairs(&outcomes);
    WriteResult {
        operation_id: req.operation_id,
        verb: req.verb,
        outcomes,
        aborted,
        affected_locations: affected,
        error_message,
        completed_pairs,
        archive_password_needed: None,
        recycle_vetoed,
        merged_into_existing: false,
        child_problems: ChildProblems::default(),
        identities: Vec::new(),
        refusal,
    }
}

/// What `path` must be according to the request. `None` when the request does not say.
fn expected_identity(req: &WriteRequest, path: &WidePath) -> Option<Option<FileIdentity>> {
    if let StepCheck::NewFile(stamp) = &req.check {
        return Some(stamp.map(|s| s.identity));
    }
    let i = req.sources.iter().position(|s| s == path)?;
    Some(req.expected_ids.as_ref()?.get(i).copied().flatten())
}

/// Take out the items that are no longer what the request was made for, and return their outcomes.
/// Also those that do not fit in the bin: the user is asked about deleting them for good, and that
/// must never be about an item that was put there since.
fn leave_out_unexpected(
    req: &WriteRequest,
    sources: &mut Vec<WidePath>,
    refused: &mut Vec<RefusedItem>,
) -> Vec<ItemOutcome> {
    let Some(ids) = &req.expected_ids else {
        return Vec::new();
    };
    let expected: std::collections::HashMap<&WidePath, _> =
        req.sources.iter().zip(ids.iter().copied()).collect();
    let mut unexpected = Vec::new();
    let mut is_expected = |src: &WidePath| {
        let id = expected.get(src).copied().flatten();
        let Err(status) = check_item_identity(src, id) else {
            return true;
        };
        unexpected.push(ItemOutcome {
            source: src.to_string_lossy(),
            destination: None,
            status,
        });
        false
    };
    sources.retain(|src| is_expected(src));
    refused.retain(|item| is_expected(&item.path));
    unexpected
}

/// Check that all items are still what the user chose.
fn check_chosen(
    req: &WriteRequest,
    chosen: &ItemIdentities,
    is_cancelled: &dyn Fn() -> bool,
) -> std::result::Result<(), UndoRefusal> {
    for src in &req.sources {
        if is_cancelled() {
            // The operation reports the cancelling itself.
            break;
        }
        let chosen = chosen.get(src).copied().flatten();
        let why = match capture_file_identity(src) {
            None => "is no longer available",
            Some(now) if chosen.is_some_and(|id| id != now) => "was replaced after selection",
            Some(_) => continue,
        };
        return Err(UndoRefusal::permanent(format!(
            "The source item '{}' {why}. Refresh and try again.",
            src.display_name()
        )));
    }
    Ok(())
}

/// An outcome with `status` for every source of the request.
fn untouched(req: &WriteRequest, status: ItemStatus) -> Vec<ItemOutcome> {
    req.sources
        .iter()
        .map(|src| ItemOutcome {
            source: src.to_string_lossy(),
            destination: None,
            status,
        })
        .collect()
}

/// Undo the creation of a folder. Only an empty folder with the expected identity is removed.
fn execute_remove_folder(req: &WriteRequest, control: &TransferControl) -> WriteResult {
    let expected = req.expected_ids.as_ref().and_then(|ids| *ids.first()?);
    let mut refusal = None;
    let status = match req.sources.first() {
        Some(folder) if !control.is_cancelled() => match remove_created_folder(folder, expected) {
            Ok(()) => ItemStatus::Completed,
            Err(e) => {
                refusal = Some(e);
                ItemStatus::Skipped
            }
        },
        _ => ItemStatus::Cancelled,
    };
    WriteResult {
        operation_id: req.operation_id,
        verb: req.verb,
        outcomes: untouched(req, status),
        aborted: control.is_cancelled() && status != ItemStatus::Completed,
        affected_locations: req.sources.iter().filter_map(|s| s.parent()).collect(),
        error_message: None,
        completed_pairs: Vec::new(),
        identities: Vec::new(),
        archive_password_needed: None,
        recycle_vetoed: Vec::new(),
        merged_into_existing: false,
        child_problems: ChildProblems::default(),
        refusal,
    }
}

fn completed_pairs(outcomes: &[ItemOutcome]) -> Vec<(WidePath, WidePath)> {
    outcomes
        .iter()
        .filter(|o| o.status == ItemStatus::Completed && !o.source.is_empty())
        .filter_map(|o| {
            let dst = o.destination.as_deref().filter(|d| !d.is_empty())?;
            Some((
                WidePath::from_str_lossless(&o.source),
                WidePath::from_str_lossless(dst),
            ))
        })
        .collect()
}

unsafe fn run_ifileop(
    req: &WriteRequest,
    sources: &[WidePath],
    sink: &IFileOperationProgressSink,
) -> Result<bool> {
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
            // Backstop for cases that neither `refusal` nor PreDeleteItem catches: documented to
            // make the shell warn before destroying an item, despite FOF_NOCONFIRMATION.
            flags |= FOFX_RECYCLEONDELETE
                | FOFX_ADDUNDORECORD
                | FOF_NOCONFIRMATION
                | FOF_SILENT
                | FOF_WANTNUKEWARNING;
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
        | WriteVerb::ExtractArchive
        | WriteVerb::Rename
        | WriteVerb::RemoveFolder => {}
    }
    unsafe {
        op.SetOperationFlags(flags)?;
    }

    let cookie = unsafe { op.Advise(sink)? };

    let queue_res = unsafe { queue_items(&op, req, sources) };
    if let Err(e) = queue_res {
        unsafe {
            let _ = op.Unadvise(cookie);
        }
        return Err(e);
    }

    #[cfg(test)]
    for src in sources {
        crate::shell::file_ops::log_action("shell", src);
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

unsafe fn queue_items(op: &IFileOperation, req: &WriteRequest, sources: &[WidePath]) -> Result<()> {
    let dest_item: Option<IShellItem> = match &req.destination {
        Some(dest) => Some(unsafe { shell_item_from_path(dest)? }),
        None => None,
    };

    for src in sources {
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
            | WriteVerb::ExtractArchive
            | WriteVerb::Rename
            | WriteVerb::RemoveFolder => {}
        }
    }
    Ok(())
}

/// Why an operation with administrator rights did not succeed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElevatedFailure {
    pub message: String,
    /// It ended before any file was touched, for example because the user declined.
    pub nothing_started: bool,
}

/// For errors while the operation is prepared.
impl From<String> for ElevatedFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            nothing_started: true,
        }
    }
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
) -> std::result::Result<(), ElevatedFailure> {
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
            ElevatedVerb::Recycle => {
                FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOFX_ADDUNDORECORD | FOF_WANTNUKEWARNING
            }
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

        let may_have_run = |message| ElevatedFailure {
            message,
            nothing_started: false,
        };
        op.PerformOperations()
            .map_err(|e| may_have_run(format!("Elevated operation failed: {}", e.message())))?;
        if op.GetAnyOperationsAborted().is_ok_and(|b| b.as_bool()) {
            return Err(may_have_run("Operation was cancelled.".to_string()));
        }
    }
    Ok(())
}

/// Denies everyone to read a file or list a folder of a test, until dropped.
#[cfg(test)]
pub(crate) struct UnreadableItem(std::path::PathBuf);

#[cfg(test)]
impl UnreadableItem {
    pub(crate) fn new(path: &std::path::Path) -> Self {
        let item = Self(path.to_path_buf());
        assert!(item.icacls(&["/deny", "*S-1-1-0:(RD)"]), "icacls failed");
        item
    }

    fn icacls(&self, args: &[&str]) -> bool {
        let mut cmd = std::process::Command::new("icacls");
        cmd.arg(&self.0).args(args);
        cmd.output().is_ok_and(|out| out.status.success())
    }
}

#[cfg(test)]
impl Drop for UnreadableItem {
    fn drop(&mut self) {
        self.icacls(&["/remove:d", "*S-1-1-0"]);
    }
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
    use std::time::Instant;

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

    /// A share that is offline can take minutes to answer.
    #[test]
    fn bl080_waiting_for_the_chosen_items_can_be_cancelled() {
        let root = std::env::temp_dir().join(format!("lc-bl080-wait-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("dest")).unwrap();
        std::fs::write(root.join("a.txt"), "x").unwrap();
        let path = |n: &str| WidePath::from_os_str(root.join(n).as_os_str());
        for verb in [WriteVerb::Move, WriteVerb::Copy, WriteVerb::Rename] {
            let req = WriteRequest {
                operation_id: 1,
                verb,
                sources: vec![path("a.txt")],
                destination: Some(path("dest")),
                rename_on_collision: false,
                owner_hwnd: 0,
                password: None,
                expected_ids: None,
                targets: match verb {
                    WriteVerb::Rename => vec![path("b.txt")],
                    _ => Vec::new(),
                },
                // Never read.
                check: StepCheck::Chosen(ChosenItems(Arc::default())),
            };
            // The Cancel button of the transfer window, or closing the main window.
            for by_window in [true, false] {
                let ctrl = TransferControl::new(verb, String::new(), String::new());
                let closing = Arc::new(AtomicBool::new(false));
                let (tx, rx) = std::sync::mpsc::channel();
                let worker = (req.clone(), Arc::clone(&closing), Arc::clone(&ctrl));
                thread::spawn(move || {
                    let (req, closing, ctrl) = worker;
                    let _ = tx.send(execute_on_sta_with_control(&req, &closing, Some(ctrl)));
                });
                let early = rx.recv_timeout(Duration::from_millis(50));
                assert!(early.is_err(), "nothing may start unchecked");
                match by_window {
                    true => ctrl.request_cancel(),
                    false => closing.store(true, Ordering::Release),
                }
                let res = rx.recv_timeout(Duration::from_secs(5)).expect("cancelled");
                assert_eq!(res.outcomes[0].status, ItemStatus::Cancelled);
                assert!(res.aborted && res.refusal.is_none());
                assert!(res.completed_pairs.is_empty());
                assert!(root.join("a.txt").exists() && !root.join("b.txt").exists());
                assert_eq!(std::fs::read_dir(root.join("dest")).unwrap().count(), 0);
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_panicking_operation_is_reported_as_unknown_and_the_next_one_runs() {
        let root = std::env::temp_dir().join(format!("lc-ops-panic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dst = root.join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(root.join("a.txt"), b"a").unwrap();
        let wide = |p: &std::path::Path| WidePath::from_os_str(p.as_os_str());

        let host = OpsStaHost::start();
        for password in [Some("test panic".to_string()), None] {
            host.submit_with_password(
                WriteVerb::Copy,
                vec![wide(&root.join("a.txt"))],
                Some(wide(&dst)),
                false,
                HWND::default(),
                password.clone(),
            )
            .unwrap();
            let res = wait_for_result(&host);
            if password.is_some() {
                assert_eq!(res.summary_counts(), (0, 0, 0, 0, 1));
                assert!(res.error_message.is_some());
                assert!(res.completed_pairs.is_empty());
                assert_eq!(res.affected_locations, [wide(&root), wide(&dst)]);
                assert!(!dst.join("a.txt").exists());
            } else {
                assert_eq!(res.summary_counts(), (1, 0, 0, 0, 0));
                assert!(dst.join("a.txt").exists());
            }
        }
        host.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bl065_child_problem_list_is_bounded_and_keeps_failures() {
        let path = |n: usize| WidePath::from_os_str(format!(r"C:\d\{n}.txt").as_ref());
        let mut problems = ChildProblems::default();
        assert_eq!(problems.describe(), None);
        problems.add(&path(0), ItemStatus::Completed, None);
        problems.add(&path(0), ItemStatus::Cancelled, None);
        assert_eq!(problems, ChildProblems::default());

        for n in 0..ChildProblems::MAX_ITEMS + 50 {
            problems.add(&path(n), ItemStatus::Skipped, None);
        }
        problems.add(&path(900), ItemStatus::Failed(32), None);
        let sharing = 0x8007_0020u32 as i32;
        problems.add(&path(901), ItemStatus::Failed(sharing), Some("why".into()));
        assert_eq!(problems.items.len(), ChildProblems::MAX_ITEMS);

        let text = problems.describe().unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "Inside folders: 2 failed, 250 skipped");
        assert!(lines[1].starts_with(r"C:\d\900.txt — Failed (error 32): "));
        assert_eq!(lines[2], r"C:\d\901.txt — Failed (error 32): why");
        assert_eq!(lines[3], r"C:\d\0.txt — Skipped");
        assert_eq!(lines.last(), Some(&"... and 52 more"));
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
            expected_ids: None,
            targets: Vec::new(),
            check: StepCheck::None,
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
            expected_ids: None,
            targets: Vec::new(),
            check: StepCheck::None,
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
        let _bin_items = OwnBinItems::new(&res);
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
            recycle_vetoed: Vec::new(),
            merged_into_existing: false,
            child_problems: ChildProblems::default(),
            identities: Vec::new(),
            refusal: None,
        };

        assert!(should_acknowledge_ole_move(&mk(
            WriteVerb::Move,
            false,
            &[ItemStatus::Completed, ItemStatus::Completed]
        )));
        let mut partly = mk(WriteVerb::Move, false, &[ItemStatus::Completed]);
        partly.child_problems.skipped = 1;
        assert!(!should_acknowledge_ole_move(&partly));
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

    /// The conflict checks without prepared sets, to compare with.
    struct PlainChecks {
        ops: Vec<InFlightOp>,
    }

    impl PlainChecks {
        fn blocks_new_item_in_dir(&self, dir: &WidePath) -> bool {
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

        fn blocks_rename(&self, target_path: &WidePath) -> bool {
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
            false
        }

        fn blocks_selection(&self, sources: &[WidePath], is_mutating_source: bool) -> bool {
            if self.ops.is_empty() || sources.is_empty() {
                return false;
            }
            let mut overlap_set = ConflictPathSet::default();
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

        fn blocks_recycle_items(&self, items: &[WidePath]) -> bool {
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

    #[test]
    fn prepared_conflict_checks_answer_like_a_comparison_of_all_paths() {
        use WriteVerb::*;
        let dirs = [
            r"C:\",
            r"C:\Data",
            r"C:\Data\Work",
            r"c:\data\WORK\Sub",
            r"C:\Data\Workshop",
            "C:\\Data\\\u{c4}\u{3a3}",
            r"\\?\C:\Data\Work",
            r"\\Server\Share",
            r"\\Server\Share\Work",
            r"\\?\UNC\server\share\Work",
        ];
        let names = [
            "a.txt",
            "A.TXT",
            "Work",
            "Sub",
            "\u{e4}\u{3c3}",
            "\u{c4}\u{3a3}",
            "a.txt.bak",
        ];
        let wide = |s: &str| WidePath::from_str_lossless(s);
        let mut paths: Vec<WidePath> = dirs.iter().map(|d| wide(d)).collect();
        for dir in dirs {
            paths.extend(
                names
                    .iter()
                    .map(|n| wide(dir).join_child(&n.encode_utf16().collect::<Vec<_>>())),
            );
        }
        paths.push(wide(r"C:\Data\Work").join_child(&[0xD800, 0x41]));
        let verbs = [
            Copy,
            Move,
            Recycle,
            PermanentDelete,
            Rename,
            CompressZip,
            ExtractArchive,
            RestoreRecycle,
            DeleteFromRecycle,
            EmptyRecycleBin,
        ];
        let mut seed = 7usize;
        let mut pick = |n: usize| {
            seed = seed
                .wrapping_mul(0x5851_F42D_4C95_7F2D)
                .wrapping_add(0x1405_7B7E_F767_814F);
            (seed >> 33) % n
        };
        let mut blocked = [0usize; 5];
        for _ in 0..4_000 {
            let ops: Vec<InFlightOp> = (0..1 + pick(2))
                .map(|_| InFlightOp {
                    verb: verbs[pick(verbs.len())],
                    sources: (0..pick(4))
                        .map(|_| paths[pick(paths.len())].clone())
                        .collect(),
                    destination: (pick(3) > 0).then(|| paths[pick(paths.len())].clone()),
                })
                .collect();
            let plain = PlainChecks { ops: ops.clone() };
            let snap = InFlightOpsSnapshot::from_ops(ops);
            let path = &paths[pick(paths.len())];
            let dir = wide(dirs[pick(dirs.len())]);
            let items: Vec<Vec<u16>> = (0..pick(3))
                .map(|i| ["", r"Sub\"][i].to_string() + names[pick(names.len())])
                .map(|n| n.encode_utf16().collect())
                .collect();
            let full: Vec<WidePath> = items.iter().map(|n| dir.join_child(n)).collect();
            let mut same = |i: usize, new: bool, old: bool| {
                assert_eq!(new, old, "{i} {path:?} {dir:?} {full:?} {:?}", plain.ops);
                blocked[i] += usize::from(new);
            };
            same(
                0,
                snap.blocks_new_item_in_dir(path),
                plain.blocks_new_item_in_dir(path),
            );
            same(1, snap.blocks_rename(path, None), plain.blocks_rename(path));
            same(
                2,
                snap.blocks_recycle_items(&full),
                plain.blocks_recycle_items(&full),
            );
            for mutating in [false, true] {
                let old = plain.blocks_selection(&full, mutating);
                same(3, snap.blocks_selection(&full, mutating), old);
                let keys = items.iter().map(|n| n.as_slice());
                same(4, snap.blocks_items_in(&dir, keys, mutating), old);
            }
        }
        assert!(
            blocked.iter().all(|&n| (100..3_900).contains(&n)),
            "{blocked:?}"
        );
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

    fn recycle_on_this_thread(
        paths: &[std::path::PathBuf],
        not_recyclable: &[&str],
    ) -> WriteResult {
        let req = WriteRequest {
            operation_id: 1,
            verb: WriteVerb::Recycle,
            sources: paths
                .iter()
                .map(|p| WidePath::from_os_str(p.as_os_str()))
                .collect(),
            destination: None,
            rename_on_collision: false,
            owner_hwnd: 0,
            password: None,
            expected_ids: None,
            targets: Vec::new(),
            check: StepCheck::None,
        };
        TEST_NOT_RECYCLABLE
            .with(|l| *l.borrow_mut() = not_recyclable.iter().map(|s| s.to_string()).collect());
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        let res = execute_on_sta(&req, &Arc::new(AtomicBool::new(false)));
        unsafe { CoUninitialize() };
        TEST_NOT_RECYCLABLE.with(|l| l.borrow_mut().clear());
        res
    }

    /// Nothing is recycled here: every item is refused before the shell is called.
    #[test]
    fn bl067_redo_of_a_delete_keeps_items_that_were_replaced_or_are_unknown() {
        let root = std::env::temp_dir().join(format!("lc-bl067-redo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let paths: Vec<WidePath> = ["replaced", "unknown", "missing"]
            .iter()
            .map(|n| WidePath::from_os_str(root.join(n).as_os_str()))
            .collect();
        std::fs::write(root.join("replaced"), b"old").unwrap();
        std::fs::write(root.join("unknown"), b"x").unwrap();
        let old = usable_identity_no_follow(&paths[0]);
        std::fs::rename(root.join("replaced"), root.join("old")).unwrap();
        std::fs::write(root.join("replaced"), b"foreign").unwrap();
        let host = OpsStaHost::start();
        host.submit_redo_recycle(paths, vec![old, None, old], HWND::default())
            .unwrap();
        let res = wait_for_result(&host);
        host.shutdown();
        let kept = std::fs::read(root.join("replaced")).unwrap();
        let unknown_kept = root.join("unknown").exists();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(kept, b"foreign");
        assert!(unknown_kept);
        assert!(res.completed_pairs.is_empty() && res.recycle_vetoed.is_empty());
        let statuses: Vec<ItemStatus> = res.outcomes.iter().map(|o| o.status).collect();
        use crate::shell::transfer::{ITEM_MISSING, ITEM_REPLACED};
        assert_eq!(statuses, [ITEM_REPLACED, ITEM_REPLACED, ITEM_MISSING]);
    }

    #[test]
    fn bl051_only_deletes_without_the_recycle_flag_are_permanent() {
        let recycle = TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32;
        assert!(!is_permanent_delete(recycle));
        assert!(!is_permanent_delete(recycle | 0x202));
        assert!(is_permanent_delete(0));
        assert!(is_permanent_delete(0x202));
    }

    #[test]
    fn bl051_partial_batch_recycles_the_rest_and_asks_only_for_vetoed_items() {
        let root = std::env::temp_dir().join(format!("lc-bl051-part-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("big_dir")).unwrap();
        std::fs::write(root.join("big_dir").join("inner.txt"), b"keep").unwrap();
        let names = ["a.txt", "big1.bin", "b.txt", "big_dir", "big2.bin", "c.txt"];
        for n in names.iter().filter(|n| **n != "big_dir") {
            std::fs::write(root.join(n), b"x").unwrap();
        }
        let paths: Vec<_> = names.iter().map(|n| root.join(n)).collect();

        let res = recycle_on_this_thread(&paths, &["big1.bin", "big_dir", "big2.bin"]);
        let left: Vec<_> = names.iter().filter(|n| root.join(n).exists()).collect();
        drop(OwnBinItems::new(&res));
        let inner_kept = root.join("big_dir").join("inner.txt").exists();
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(left, [&"big1.bin", &"big_dir", &"big2.bin"]);
        assert!(inner_kept);
        assert!(!res.aborted, "a veto is not a user cancel");
        assert_eq!(res.outcomes.len(), names.len());
        assert_eq!(res.completed_pairs.len(), 3);
        assert_eq!(res.summary_counts(), (3, 0, 0, 3, 0));
        assert!(res.recycle_vetoed.iter().all(|i| i.identity.is_some()));
        assert_eq!(
            res.recycle_vetoed
                .iter()
                .map(|i| i.path.clone())
                .collect::<Vec<_>>(),
            [&paths[1], &paths[3], &paths[4]].map(|p| WidePath::from_os_str(p.as_os_str()))
        );
        let prompt = res.recycle_veto_prompt().expect("must ask");
        assert!(prompt.body.contains("3 other item(s) were recycled"));
        assert_eq!(
            prompt.details.as_deref(),
            Some("big1.bin\nbig_dir\nbig2.bin")
        );
        // `aborted` is also set when another item merely failed; that must not hide the question.
        let mut with_other_failure = res;
        with_other_failure.aborted = true;
        assert_eq!(with_other_failure.recycle_veto_prompt(), Some(prompt));
    }

    /// The shell reports long names, also for items that were given to it with short ones.
    #[test]
    fn bl148_a_vetoed_item_is_recognized_by_its_short_path() {
        use windows::Win32::Storage::FileSystem::GetShortPathNameW;
        let root = std::env::temp_dir().join(format!("lc-bl148-short-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let root_z = WidePath::from_os_str(root.as_os_str()).to_wide_z();
        let mut buf = [0u16; 1024];
        let len = unsafe { GetShortPathNameW(PCWSTR(root_z.as_ptr()), Some(&mut buf)) } as usize;
        assert!(len > 0 && len < buf.len());
        // The same as `root` on a volume without short names.
        let short = std::path::PathBuf::from(WidePath::from_slice(&buf[..len]).to_os_string());
        let paths = ["a.txt", "big.bin", "b.txt"].map(|n| short.join(n));
        for p in &paths {
            std::fs::write(p, b"x").unwrap();
        }
        let res = recycle_on_this_thread(&paths, &["big.bin"]);
        drop(OwnBinItems::new(&res));
        let left = paths.each_ref().map(|p| p.exists());
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(left, [false, true, false], "{res:?}");
        assert_eq!(res.summary_counts(), (2, 0, 0, 1, 0));
        let vetoed: Vec<_> = res.recycle_vetoed.iter().map(|i| i.path.clone()).collect();
        assert_eq!(vetoed, [WidePath::from_os_str(paths[1].as_os_str())]);
        assert!(res.recycle_veto_prompt().is_some());
    }

    #[test]
    fn bl051_unknown_size_or_bin_is_refused() {
        use RefusalReason::*;
        assert_eq!(refusal(Some(0), Some(0)), None);
        assert_eq!(refusal(Some(10), Some(10)), None);
        assert_eq!(refusal(Some(11), Some(10)), Some(TooLarge));
        assert_eq!(refusal(None, Some(10)), Some(SizeUnknown));
        assert_eq!(refusal(Some(1), None), Some(NoBin));
        assert_eq!(refusal(None, None), Some(NoBin));
    }

    /// The link's own path leads to the volume it points at, which may have a larger bin.
    #[test]
    fn bl051_capacity_is_looked_up_for_the_folder_even_if_a_junction_is_first() {
        let root = std::env::temp_dir().join(format!("lc-bl051-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::write(root.join("large.bin"), [0u8; 200]).unwrap();
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(root.join("link"))
            .arg(root.join("target"))
            .output()
            .unwrap();
        assert!(out.status.success());
        let wp = |p: std::path::PathBuf| WidePath::from_os_str(p.as_os_str());
        let (link, large) = (wp(root.join("link")), wp(root.join("large.bin")));
        let folder = wp(root.clone());
        let capacity = |p: &WidePath| Some(if *p == folder { 100 } else { 1000 });
        let (fits, refused) =
            split_by_bin_fit(&[link.clone(), large.clone()], &capacity, &|_| (), &|| {
                false
            });
        std::fs::remove_dir(root.join("link")).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(fits, [link]);
        assert_eq!(refused.len(), 1);
        assert_eq!(
            (&refused[0].path, refused[0].reason),
            (&large, RefusalReason::TooLarge)
        );
    }

    /// The user is asked to delete an item for good if it does not fit in the bin.
    #[test]
    fn bl067_a_replaced_item_that_does_not_fit_in_the_bin_is_not_offered_for_deletion() {
        let root = std::env::temp_dir().join(format!("lc-bl067-fit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let paths = ["same", "replaced", "gone", "small"]
            .map(|n| WidePath::from_os_str(root.join(n).as_os_str()));
        for n in ["same", "replaced", "gone", "small"] {
            std::fs::write(root.join(n), "deleted before").unwrap();
        }
        let ids = paths.each_ref().map(usable_identity_no_follow);
        std::fs::rename(root.join("replaced"), root.join("original")).unwrap();
        std::fs::write(root.join("replaced"), "foreign").unwrap();
        std::fs::remove_file(root.join("gone")).unwrap();
        let req = WriteRequest {
            operation_id: 1,
            verb: WriteVerb::Recycle,
            sources: paths.to_vec(),
            destination: None,
            rename_on_collision: false,
            owner_hwnd: 0,
            password: None,
            expected_ids: Some(ids.to_vec()),
            targets: Vec::new(),
            check: StepCheck::History,
        };
        let mut sources = vec![paths[3].clone()];
        let mut refused: Vec<RefusedItem> = paths[..3]
            .iter()
            .map(|p| RefusedItem::new(p, RefusalReason::TooLarge))
            .collect();
        let left_out = leave_out_unexpected(&req, &mut sources, &mut refused);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(sources, [paths[3].clone()]);
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert_eq!(refused[0].path, paths[0]);
        let statuses: Vec<ItemStatus> = left_out.iter().map(|o| o.status).collect();
        use crate::shell::transfer::{ITEM_MISSING, ITEM_REPLACED};
        assert_eq!(statuses, [ITEM_REPLACED, ITEM_MISSING]);
    }

    #[test]
    fn bl051_a_failed_item_does_not_stop_the_items_after_it() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = std::env::temp_dir().join(format!("lc-bl051-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // After the veto, items go in small passes, so the locked one ends a pass of its own.
        let paths = ["big.bin", "locked.txt", "b.txt", "c.txt"].map(|n| root.join(n));
        for p in &paths {
            std::fs::write(p, b"x").unwrap();
        }
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&paths[1])
            .unwrap();
        let res = recycle_on_this_thread(&paths, &["big.bin"]);
        drop(lock);
        drop(OwnBinItems::new(&res));
        let left = paths.each_ref().map(|p| p.exists());
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(left, [true, true, false, false], "{res:?}");
        assert!(!res.aborted);
        assert_eq!(res.outcomes.len(), 4);
        assert_eq!(res.summary_counts().0, 2);
        assert_eq!(res.recycle_vetoed.len(), 1);
    }

    /// The question can stay open for a long time, so the same path may hold something else.
    #[test]
    fn bl051_confirmed_delete_keeps_an_item_that_was_replaced_meanwhile() {
        let root = std::env::temp_dir().join(format!("lc-bl051-ids-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("dir")).unwrap();
        let names = ["same.bin", "replaced.bin", "dir", "unknown.bin"];
        for n in names.iter().filter(|n| **n != "dir") {
            std::fs::write(root.join(n), b"x").unwrap();
        }
        let sources: Vec<_> = names
            .iter()
            .map(|n| WidePath::from_os_str(root.join(n).as_os_str()))
            .collect();
        let mut expected: Vec<_> = sources
            .iter()
            .map(|p| RefusedItem::new(p, RefusalReason::TooLarge).identity)
            .collect();
        assert!(expected.iter().all(Option::is_some));
        expected[3] = None;
        // Renaming keeps the old files alive, so their file IDs cannot be reused.
        for n in ["replaced.bin", "dir"] {
            std::fs::rename(root.join(n), root.join(format!("old-{n}"))).unwrap();
        }
        std::fs::write(root.join("replaced.bin"), b"new").unwrap();
        std::fs::create_dir(root.join("dir")).unwrap();
        std::fs::write(root.join("dir").join("new.txt"), b"new").unwrap();

        let req = WriteRequest {
            operation_id: 1,
            verb: WriteVerb::PermanentDelete,
            sources,
            destination: None,
            rename_on_collision: false,
            owner_hwnd: 0,
            password: None,
            expected_ids: Some(expected),
            targets: Vec::new(),
            check: StepCheck::None,
        };
        let res = execute_on_sta(&req, &Arc::new(AtomicBool::new(false)));
        let left = names.map(|n| root.join(n).exists());
        let new_kept = root.join("dir").join("new.txt").exists();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(left, [false, true, true, true]);
        assert!(new_kept);
        assert_eq!(res.summary_counts(), (1, 3, 0, 0, 0));
        assert!(
            res.error_message
                .is_some_and(|m| m.contains("'replaced.bin' was not deleted"))
        );
    }

    #[test]
    fn bl051_preflight_refuses_only_items_larger_than_the_bin() {
        let root = std::env::temp_dir().join(format!("lc-bl051-pre-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("dir")).unwrap();
        std::fs::write(root.join("small.bin"), [0u8; 10]).unwrap();
        std::fs::write(root.join("large.bin"), [0u8; 200]).unwrap();
        std::fs::write(root.join("dir").join("in.bin"), [0u8; 200]).unwrap();
        let wp = |n: &str| WidePath::from_os_str(root.join(n).as_os_str());
        let all = [wp("small.bin"), wp("large.bin"), wp("dir"), wp("missing")];
        let small_bin = split_by_bin_fit(&all, &|_| Some(100), &|_| (), &|| false);
        let unknown_bin = split_by_bin_fit(&all[..1], &|_| None, &|_| (), &|| false);
        let cancelled = split_by_bin_fit(&all, &|_| Some(100), &|_| (), &|| true);
        let real_capacity = recycle_bin_capacity(&all[0]);
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(small_bin.0, [all[0].clone(), all[3].clone()]);
        let reasons = |r: &[RefusedItem]| -> Vec<_> {
            r.iter().map(|i| (i.path.clone(), i.reason)).collect()
        };
        assert_eq!(
            reasons(&small_bin.1),
            [
                (all[1].clone(), RefusalReason::TooLarge),
                (all[2].clone(), RefusalReason::TooLarge)
            ]
        );
        assert!(unknown_bin.0.is_empty());
        assert_eq!(
            reasons(&unknown_bin.1),
            [(all[0].clone(), RefusalReason::NoBin)]
        );
        assert_eq!(cancelled, (all.to_vec(), vec![]));
        assert!(real_capacity.is_some_and(|c| c > 0), "{real_capacity:?}");
    }

    #[test]
    fn bl051_prompt_names_what_will_be_destroyed() {
        let prompt_for = |paths: &[String], reasons: &[RefusalReason]| {
            WriteResult {
                operation_id: 1,
                verb: WriteVerb::Recycle,
                outcomes: Vec::new(),
                aborted: false,
                affected_locations: Vec::new(),
                error_message: None,
                completed_pairs: Vec::new(),
                archive_password_needed: None,
                recycle_vetoed: paths
                    .iter()
                    .zip(reasons.iter().cycle())
                    .map(|(p, reason)| RefusedItem {
                        path: WidePath::from_str_lossless(p),
                        reason: *reason,
                        identity: None,
                    })
                    .collect(),
                merged_into_existing: false,
                child_problems: ChildProblems::default(),
                identities: Vec::new(),
                refusal: None,
            }
            .recycle_veto_prompt()
        };
        use RefusalReason::*;
        let prompt = |paths: &[String]| prompt_for(paths, &[TooLarge]);
        assert_eq!(prompt(&[]), None);
        let one = prompt(&[r"C:\A\big.iso".to_string()]).unwrap();
        assert!(one.body.contains("Permanently delete 'big.iso' instead?"));
        assert!(one.body.contains("in \"A\"") && one.details.is_none());

        let split = prompt(&[r"C:\A\x".to_string(), r"C:\B\y".to_string()]).unwrap();
        assert_eq!(split.details.as_deref(), Some("C:\\A\\x\nC:\\B\\y"));
        assert!(!split.body.contains(" in \"") && !split.body.contains("selected"));

        let pair = [r"C:\A\x".to_string(), r"C:\A\y".to_string()];
        assert!(
            prompt(&pair)
                .unwrap()
                .body
                .contains("2 items in \"A\" are too large for")
        );
        let unknown = prompt_for(&pair[..1], &[SizeUnknown]).unwrap().body;
        assert!(unknown.contains("size of 'x' in \"A\" could not be checked"));
        assert!(!unknown.contains("too large"));
        let mixed = prompt_for(&pair, &[TooLarge, SizeUnknown]).unwrap();
        assert_eq!(
            mixed.details.as_deref(),
            Some("x (too large)\ny (size could not be checked)")
        );

        let many: Vec<String> = (0..53).map(|i| format!(r"C:\A\f{i}")).collect();
        let details = prompt(&many).unwrap().details.unwrap();
        assert_eq!(details.lines().count(), 51);
        assert!(details.ends_with("f49\nand 3 more"));
    }

    #[test]
    fn bl051_every_shell_cancel_code_counts_as_cancel() {
        assert!(is_cancel_hr(E_ABORT));
        assert!(is_cancel_hr(COPYENGINE_E_USER_CANCELLED));
        assert!(is_cancel_hr(HRESULT(0x800704C7u32 as i32)));
        assert!(!is_cancel_hr(S_OK));
        assert!(!is_cancel_hr(COPYENGINE_E_RECYCLE_FORCE_NUKE));
    }

    #[test]
    fn bl051_normal_recycle_is_not_vetoed() {
        let root = std::env::temp_dir().join(format!("lc-bl051-ok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let f = root.join("normal.txt");
        std::fs::write(&f, b"x").unwrap();
        let res = recycle_on_this_thread(std::slice::from_ref(&f), &[]);
        drop(OwnBinItems::new(&res));
        let gone = !f.exists();
        let _ = std::fs::remove_dir_all(&root);
        assert!(gone);
        assert_eq!(res.summary_counts(), (1, 0, 0, 0, 0));
        assert!(res.recycle_vetoed.is_empty() && res.recycle_veto_prompt().is_none());
    }

    /// Uses the shell's own flags for a genuinely permanent delete, not the simulated ones.
    #[test]
    fn bl051_sink_stops_a_real_permanent_delete() {
        let root = std::env::temp_dir().join(format!("lc-bl051-nuke-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("dir")).unwrap();
        let inner = root.join("dir").join("inner.txt");
        std::fs::write(&inner, b"x").unwrap();
        let sink = windows::core::ComObject::new(OpProgressSink::new(
            Arc::new(AtomicBool::new(false)),
            None,
        ));
        let sink_iface: IFileOperationProgressSink = sink.to_interface();
        let run = unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).unwrap();
            op.SetOperationFlags(FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI)
                .unwrap();
            op.Advise(&sink_iface).unwrap();
            let dir = WidePath::from_os_str(root.join("dir").as_os_str());
            op.DeleteItem(&shell_item_from_path(&dir).unwrap(), None)
                .unwrap();
            op.PerformOperations()
        };
        let kept = inner.exists();
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            kept,
            "the veto must leave the folder and its contents alone"
        );
        assert_eq!(run.unwrap_err().code(), COPYENGINE_E_RECYCLE_FORCE_NUKE);
        assert!(sink.vetoed.lock().unwrap().is_some());
        assert!(!sink.saw_aborted.load(Ordering::Acquire));
    }
}
