//! Pure Win32 IPC v2 client (`WM_COPYDATA` / `EVERYTHING_IPC_COPYDATA_QUERY2W`) for
//! querying Voidtools Everything's index directly without external DLLs or `es.exe`.
//!
//! Compatible with Everything 1.4.1+, Everything 1.5 alpha (`1.5a` instance or
//! `alpha_instance=0`), and Everything 1.5 beta.

use crate::model::entry::{FILE_ATTR_DIRECTORY, is_entry_visible};
use crate::model::location::WidePath;
use crate::settings::EverythingMode;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Storage::FileSystem::{GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    FindWindowW, GWLP_USERDATA, GetWindowLongPtrW, HWND_MESSAGE, IsWindow, MSG, MSGFLT_ALLOW,
    MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, PostMessageW, QS_ALLINPUT,
    RegisterClassExW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, SetWindowLongPtrW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_APP, WM_COPYDATA, WM_USER, WNDCLASSEXW,
};
use windows::core::PCWSTR;

/// Everything IPC v2 `WM_COPYDATA` `dwData` identifier for UTF-16 queries.
const EVERYTHING_IPC_COPYDATA_QUERY2W: usize = 18;

/// Verified read-only `WM_USER` readiness commands (`everything_ipc.h`).
/// Never send unverified `WM_USER` IDs (e.g. 409+ trigger DB saves/rebuilds).
const EVERYTHING_IPC_IS_DB_LOADED: usize = 401;
const EVERYTHING_IPC_IS_DB_BUSY: usize = 402;

/// `EVERYTHING_IPC_QUERY2` request flags.
const EVERYTHING_IPC_QUERY2_REQUEST_NAME: u32 = 0x0000_0001;
const EVERYTHING_IPC_QUERY2_REQUEST_PATH: u32 = 0x0000_0002;
#[allow(dead_code)]
const EVERYTHING_IPC_QUERY2_REQUEST_FULL_PATH_AND_NAME: u32 = 0x0000_0004;
#[allow(dead_code)]
const EVERYTHING_IPC_QUERY2_REQUEST_EXTENSION: u32 = 0x0000_0008;
const EVERYTHING_IPC_QUERY2_REQUEST_SIZE: u32 = 0x0000_0010;
#[allow(dead_code)]
const EVERYTHING_IPC_QUERY2_REQUEST_DATE_CREATED: u32 = 0x0000_0020;
const EVERYTHING_IPC_QUERY2_REQUEST_DATE_MODIFIED: u32 = 0x0000_0040;
#[allow(dead_code)]
const EVERYTHING_IPC_QUERY2_REQUEST_DATE_ACCESSED: u32 = 0x0000_0080;
#[allow(dead_code)]
const EVERYTHING_IPC_QUERY2_REQUEST_ATTRIBUTES: u32 = 0x0000_0100;

/// Fast-indexed metadata flags (`NAME | PATH | SIZE | DATE_MODIFIED`).
/// Intentionally omits `REQUEST_ATTRIBUTES (0x100)` because `index_attributes=0`
/// is Everything's default and requesting it triggers synchronous disk `GetFileAttributesW` stalls.
const REQUEST_FLAGS_FAST: u32 = EVERYTHING_IPC_QUERY2_REQUEST_NAME
    | EVERYTHING_IPC_QUERY2_REQUEST_PATH
    | EVERYTHING_IPC_QUERY2_REQUEST_SIZE
    | EVERYTHING_IPC_QUERY2_REQUEST_DATE_MODIFIED;

/// Always request RAM-indexed `NAME_ASCENDING` sort; LightCommander sorts by its own `SortSpec`.
const EVERYTHING_IPC_SORT_NAME_ASCENDING: u32 = 1;

/// `EVERYTHING_IPC_ITEM2.flags` bit indicating a folder/directory.
const EVERYTHING_IPC_FOLDER: u32 = 0x0000_0001;

/// Posted by `reply_wnd_proc` to wake `MsgWaitForMultipleObjects` / `PeekMessageW` immediately
/// after receiving the sent (non-queued) `WM_COPYDATA` reply.
const WM_APP_REPLY_READY: u32 = WM_APP + 0x51;

const READY_CHECK_TIMEOUT_MS: u32 = 500;
const SEND_TIMEOUT_MS: u32 = 2_000;
const PAGE_REPLY_TIMEOUT: Duration = Duration::from_millis(2_000);
const PROBE_REPLY_TIMEOUT: Duration = Duration::from_millis(1_000);
const CANCEL_POLL_MS: u32 = 20;
const DEFAULT_PAGE_SIZE: usize = 2_000;
const MAX_PAGE_SIZE: usize = 50_000;
const MAX_IPC_REPLY_BYTES: usize = 64 * 1024 * 1024;

const REPLY_WND_CLASS: &[u16] = &[
    b'L' as u16,
    b'i' as u16,
    b'g' as u16,
    b'h' as u16,
    b't' as u16,
    b'C' as u16,
    b'o' as u16,
    b'm' as u16,
    b'm' as u16,
    b'a' as u16,
    b'n' as u16,
    b'd' as u16,
    b'e' as u16,
    b'r' as u16,
    b'.' as u16,
    b'E' as u16,
    b'v' as u16,
    b'I' as u16,
    b'p' as u16,
    b'c' as u16,
    0,
];

static REPLY_CLASS_REGISTERED: OnceLock<bool> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EverythingMatchMode {
    Literal,
    Wildcard,
    Regex,
}

#[derive(Clone, Debug)]
pub struct EverythingQuery {
    pub root_dir: WidePath,
    pub pattern: String,
    pub mode: EverythingMatchMode,
    pub max_results: usize,
    pub page_size: usize,
    pub show_hidden: bool,
    pub show_protected_system: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EverythingItem {
    pub name: Vec<u16>,
    pub rel_dir: Vec<u16>,
    pub is_dir: bool,
    pub attrs: u32,
    pub size: u64,
    pub modified_ft: u64,
}

#[derive(Clone, Debug)]
pub struct EverythingBatch {
    pub items: Vec<EverythingItem>,
    pub total_matches: u32,
    #[allow(dead_code)]
    pub offset: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EverythingSearchSummary {
    #[allow(dead_code)]
    pub returned: usize,
    pub total_matches: u32,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum EverythingIpcError {
    Disabled,
    NotRunning,
    DbNotReady,
    InvalidPath,
    UnindexedPath,
    Timeout,
    Cancelled,
    ProtocolError(String),
}

/// Wire header for `EVERYTHING_IPC_COPYDATA_QUERY2W` (28 bytes, followed by NUL-terminated UTF-16LE).
#[repr(C)]
#[derive(Clone, Copy)]
struct EverythingIpcQuery2 {
    reply_hwnd: u32,
    reply_copydata_message: u32,
    search_flags: u32,
    offset: u32,
    max_results: u32,
    request_flags: u32,
    sort_type: u32,
}

const _: () = assert!(std::mem::size_of::<EverythingIpcQuery2>() == 28);

struct ReplyState {
    expected_token: u32,
    reply_bytes: Option<Vec<u8>>,
}

/// Reusable, thread-affine Everything IPC v2 client.
///
/// Create and use this on the dedicated `lc-search` worker thread; the hidden `HWND_MESSAGE`
/// window is lazily allocated on the first query and destroyed cleanly on `Drop`.
pub struct EverythingIpcClient {
    reply_hwnd: Option<HWND>,
    reply_state: Option<Box<ReplyState>>,
    next_token: u32,
}

impl Default for EverythingIpcClient {
    fn default() -> Self {
        Self::new()
    }
}

impl EverythingIpcClient {
    pub fn new() -> Self {
        Self {
            reply_hwnd: None,
            reply_state: None,
            next_token: 0x1000,
        }
    }

    /// Execute a paginated, streaming subfolder search against Everything's in-memory index.
    ///
    /// Returns `Err(EverythingIpcError::UnindexedPath)` if the first page reports zero matches
    /// and the lightweight `folder: path:wfn:` probe confirms the directory is not indexed by
    /// Everything, allowing callers to fall back cleanly to recursive filesystem traversal.
    pub fn search_streaming(
        &mut self,
        mode: EverythingMode,
        query: &EverythingQuery,
        cancel: &AtomicBool,
        mut on_batch: impl FnMut(EverythingBatch) -> bool,
    ) -> Result<EverythingSearchSummary, EverythingIpcError> {
        if mode == EverythingMode::Disabled {
            return Err(EverythingIpcError::Disabled);
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(EverythingIpcError::Cancelled);
        }

        let norm = normalize_fs_root(&query.root_dir).ok_or(EverythingIpcError::InvalidPath)?;
        let ev_hwnd = find_ready_everything_window()?;
        self.ensure_reply_window()?;

        let search_str = build_everything_query_filtered(
            &norm.scope_with_slash,
            &query.pattern,
            query.mode,
            query.show_protected_system,
        );
        let max_results = query.max_results.max(1);
        let page_size = if query.page_size == 0 {
            DEFAULT_PAGE_SIZE
        } else {
            query.page_size.clamp(1, MAX_PAGE_SIZE)
        };

        let mut root_ext_prefix = query.root_dir.to_extended_wide_z();
        root_ext_prefix.pop(); // drop trailing NUL
        if root_ext_prefix.last() != Some(&(b'\\' as u16)) {
            root_ext_prefix.push(b'\\' as u16);
        }
        let mut dir_vis_cache: HashMap<Vec<u16>, bool> = HashMap::new();
        let mut path_buf: Vec<u16> = Vec::with_capacity(root_ext_prefix.len() + 128);

        let mut offset: u32 = 0;
        let mut returned: usize = 0;
        let mut total_matches: u32 = 0;
        let mut stopped_early = false;

        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(EverythingIpcError::Cancelled);
            }
            let remaining = max_results.saturating_sub(returned);
            if remaining == 0 {
                break;
            }
            let ask = remaining.min(page_size).min(u32::MAX as usize) as u32;

            let raw = self.send_query_raw(
                ev_hwnd,
                &search_str,
                offset,
                ask,
                REQUEST_FLAGS_FAST,
                PAGE_REPLY_TIMEOUT,
                cancel,
            )?;

            let parsed = parse_reply_list2(&raw, &norm.root_no_slash_utf16)?;
            total_matches = parsed.totitems;

            // Zero-cost unindexed-directory detection: only probe when the very first page has 0 hits.
            if offset == 0 && parsed.totitems == 0 {
                let indexed = self.probe_dir_indexed(ev_hwnd, &norm.root_no_slash, cancel)?;
                if !indexed {
                    return Err(EverythingIpcError::UnindexedPath);
                }
                return Ok(EverythingSearchSummary {
                    returned: 0,
                    total_matches: 0,
                    truncated: false,
                });
            }

            let raw_fetched = parsed.numitems as usize;
            let filtered_items = filter_and_enrich_everything_items(
                parsed.items,
                &root_ext_prefix,
                query.show_hidden,
                query.show_protected_system,
                &mut dir_vis_cache,
                &mut path_buf,
                cancel,
            );
            if cancel.load(Ordering::Relaxed) {
                return Err(EverythingIpcError::Cancelled);
            }

            let batch_len = filtered_items.len();
            returned = returned.saturating_add(batch_len);

            if !filtered_items.is_empty() {
                let keep_going = on_batch(EverythingBatch {
                    items: filtered_items,
                    total_matches: parsed.totitems,
                    offset,
                });
                if !keep_going {
                    stopped_early = true;
                    break;
                }
            }

            let next_offset = offset.saturating_add(parsed.numitems);
            if raw_fetched == 0 || next_offset >= parsed.totitems {
                offset = next_offset;
                break;
            }
            offset = next_offset;
        }

        let truncated = stopped_early
            || (offset < total_matches)
            || (returned < total_matches as usize && returned >= max_results);

        Ok(EverythingSearchSummary {
            returned,
            total_matches,
            truncated,
        })
    }

    fn probe_dir_indexed(
        &mut self,
        ev_hwnd: HWND,
        root_no_slash: &str,
        cancel: &AtomicBool,
    ) -> Result<bool, EverythingIpcError> {
        let probe_query = build_indexed_probe_query(root_no_slash);
        let raw = self.send_query_raw(
            ev_hwnd,
            &probe_query,
            0,
            1,
            EVERYTHING_IPC_QUERY2_REQUEST_NAME,
            PROBE_REPLY_TIMEOUT,
            cancel,
        )?;
        let header = parse_reply_header(&raw)?;
        Ok(header.totitems >= 1)
    }

    fn ensure_reply_window(&mut self) -> Result<HWND, EverythingIpcError> {
        if let Some(hwnd) = self.reply_hwnd
            && unsafe { IsWindow(Some(hwnd)).as_bool() }
        {
            return Ok(hwnd);
        }

        let hinst = unsafe {
            GetModuleHandleW(PCWSTR::null())
                .map(|m| HINSTANCE(m.0))
                .unwrap_or_default()
        };

        let registered = *REPLY_CLASS_REGISTERED.get_or_init(|| {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(reply_wnd_proc),
                hInstance: hinst,
                lpszClassName: PCWSTR(REPLY_WND_CLASS.as_ptr()),
                ..Default::default()
            };
            unsafe { RegisterClassExW(&wc) != 0 }
        });

        if !registered {
            return Err(EverythingIpcError::ProtocolError(
                "RegisterClassExW failed for Everything IPC reply window".to_string(),
            ));
        }

        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(REPLY_WND_CLASS.as_ptr()),
                PCWSTR::null(),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(hinst),
                None,
            )
        }
        .map_err(|e| {
            EverythingIpcError::ProtocolError(format!("CreateWindowExW failed: {}", e.message()))
        })?;

        let mut state = Box::new(ReplyState {
            expected_token: 0,
            reply_bytes: None,
        });
        let state_ptr = (&mut *state) as *mut ReplyState as isize;
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr);
            let _ = ChangeWindowMessageFilterEx(hwnd, WM_COPYDATA, MSGFLT_ALLOW, None);
        }

        self.reply_state = Some(state);
        self.reply_hwnd = Some(hwnd);
        Ok(hwnd)
    }

    #[allow(clippy::too_many_arguments)]
    fn send_query_raw(
        &mut self,
        ev_hwnd: HWND,
        search_str: &str,
        offset: u32,
        max_results: u32,
        request_flags: u32,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>, EverythingIpcError> {
        let reply_hwnd = self.ensure_reply_window()?;
        self.next_token = self.next_token.wrapping_add(1);
        if self.next_token == 0 {
            self.next_token = 1;
        }
        let token = self.next_token;

        if let Some(state) = self.reply_state.as_mut() {
            state.expected_token = token;
            state.reply_bytes = None;
        }

        let payload = encode_query2_payload(
            reply_hwnd.0 as usize as u32,
            token,
            0, // search_flags MUST be 0 so path-scope syntax works alongside inline modifiers
            offset,
            max_results,
            request_flags,
            EVERYTHING_IPC_SORT_NAME_ASCENDING,
            search_str,
        );

        let cds = COPYDATASTRUCT {
            dwData: EVERYTHING_IPC_COPYDATA_QUERY2W,
            cbData: payload.len() as u32,
            lpData: payload.as_ptr() as *mut c_void,
        };

        let mut send_res: usize = 0;
        let ok = unsafe {
            SendMessageTimeoutW(
                ev_hwnd,
                WM_COPYDATA,
                WPARAM(reply_hwnd.0 as usize),
                LPARAM(&cds as *const COPYDATASTRUCT as isize),
                SMTO_ABORTIFHUNG,
                SEND_TIMEOUT_MS,
                Some(&mut send_res),
            )
        };

        if ok.0 == 0 || send_res == 0 {
            self.clear_pending_token();
            if unsafe { !IsWindow(Some(ev_hwnd)).as_bool() } {
                return Err(EverythingIpcError::NotRunning);
            }
            return Err(EverythingIpcError::Timeout);
        }

        // Check if Everything delivered the reply synchronously during SendMessageTimeoutW.
        if let Some(bytes) = self.take_reply() {
            return Ok(bytes);
        }

        let deadline = Instant::now() + timeout;
        let mut msg = MSG::default();

        loop {
            if cancel.load(Ordering::Relaxed) {
                self.clear_pending_token();
                return Err(EverythingIpcError::Cancelled);
            }

            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = DispatchMessageW(&msg);
                }
            }

            if let Some(bytes) = self.take_reply() {
                return Ok(bytes);
            }

            let now = Instant::now();
            if now >= deadline {
                self.clear_pending_token();
                return Err(EverythingIpcError::Timeout);
            }

            let wait_ms = deadline
                .saturating_duration_since(now)
                .as_millis()
                .min(CANCEL_POLL_MS as u128) as u32;
            let wait_ms = wait_ms.max(1);

            unsafe {
                let _ = MsgWaitForMultipleObjects(None, false, wait_ms, QS_ALLINPUT);
            }
        }
    }

    fn take_reply(&mut self) -> Option<Vec<u8>> {
        let state = self.reply_state.as_mut()?;
        let bytes = state.reply_bytes.take()?;
        state.expected_token = 0;
        Some(bytes)
    }

    fn clear_pending_token(&mut self) {
        if let Some(state) = self.reply_state.as_mut() {
            state.expected_token = 0;
            state.reply_bytes = None;
        }
    }
}

impl Drop for EverythingIpcClient {
    fn drop(&mut self) {
        // Destroy the HWND *before* dropping `reply_state` so `reply_wnd_proc` never observes a
        // dangling `GWLP_USERDATA` pointer.
        if let Some(hwnd) = self.reply_hwnd.take() {
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
            }
        }
        self.reply_state = None;
    }
}

unsafe extern "system" fn reply_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_COPYDATA {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut ReplyState;
        if !ptr.is_null() && lparam.0 != 0 {
            let cds = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
            let state = unsafe { &mut *ptr };
            if state.expected_token != 0 && cds.dwData == state.expected_token as usize {
                let cb = cds.cbData as usize;
                if cb <= MAX_IPC_REPLY_BYTES {
                    let bytes = if cb == 0 || cds.lpData.is_null() {
                        Vec::new()
                    } else {
                        unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cb) }.to_vec()
                    };
                    state.reply_bytes = Some(bytes);
                    let _ = unsafe {
                        PostMessageW(Some(hwnd), WM_APP_REPLY_READY, WPARAM(0), LPARAM(0))
                    };
                }
                return LRESULT(1);
            }
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Discover a running Everything IPC window (1.4 / 1.5 beta / 1.5a) and verify DB readiness.
pub fn find_ready_everything_window() -> Result<HWND, EverythingIpcError> {
    let ev_hwnd = find_everything_ipc_window().ok_or(EverythingIpcError::NotRunning)?;

    let mut loaded: usize = 0;
    let ok_loaded = unsafe {
        SendMessageTimeoutW(
            ev_hwnd,
            WM_USER,
            WPARAM(EVERYTHING_IPC_IS_DB_LOADED),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            READY_CHECK_TIMEOUT_MS,
            Some(&mut loaded),
        )
    };
    if ok_loaded.0 == 0 || loaded == 0 {
        return Err(EverythingIpcError::DbNotReady);
    }

    let mut busy: usize = 0;
    let ok_busy = unsafe {
        SendMessageTimeoutW(
            ev_hwnd,
            WM_USER,
            WPARAM(EVERYTHING_IPC_IS_DB_BUSY),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            READY_CHECK_TIMEOUT_MS,
            Some(&mut busy),
        )
    };
    if ok_busy.0 == 0 || busy != 0 {
        return Err(EverythingIpcError::DbNotReady);
    }

    Ok(ev_hwnd)
}

/// Locate the Everything IPC notification window (`EVERYTHING_TASKBAR_NOTIFICATION`, then `(1.5a)`).
pub fn find_everything_ipc_window() -> Option<HWND> {
    const CLASSES: &[&str] = &[
        "EVERYTHING_TASKBAR_NOTIFICATION\0",
        "EVERYTHING_TASKBAR_NOTIFICATION_(1.5a)\0",
    ];
    for cls in CLASSES {
        let wide: Vec<u16> = cls.encode_utf16().collect();
        if let Ok(hwnd) = unsafe { FindWindowW(PCWSTR(wide.as_ptr()), PCWSTR::null()) }
            && !hwnd.0.is_null()
        {
            return Some(hwnd);
        }
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct NormalizedRoot {
    scope_with_slash: String,
    root_no_slash: String,
    root_no_slash_utf16: Vec<u16>,
}

/// Normalize a `WidePath` for Everything path scoping.
/// Strips `\\?\` / `\\?\UNC\` extended prefixes and rejects virtual/non-filesystem paths.
fn normalize_fs_root(path: &WidePath) -> Option<NormalizedRoot> {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('"') {
        return None;
    }

    // Normalize slashes and strip extended-length prefix if present.
    let mut s = trimmed.replace('/', "\\");
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        s = format!(r"\\{rest}");
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        s = rest.to_string();
    }

    // Must be a local drive path (`X:\...` or `X:`) or UNC path (`\\server\share...`).
    let bytes = s.as_bytes();
    let is_drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    let is_unc = s.starts_with(r"\\") && s.len() > 2;
    if !is_drive && !is_unc {
        return None;
    }

    if is_drive && bytes.len() == 2 {
        s.push('\\');
    }

    // Build `root_no_slash` (e.g. `D:\` -> `D:`, `C:\Users\Foo\` -> `C:\Users\Foo`).
    let root_no_slash = s.trim_end_matches('\\').to_string();
    if root_no_slash.is_empty() || (is_unc && !root_no_slash[2..].contains('\\')) {
        // Reject bare `\\server` without a share component.
        return None;
    }

    let mut scope_with_slash = root_no_slash.clone();
    scope_with_slash.push('\\');
    let root_no_slash_utf16: Vec<u16> = root_no_slash.encode_utf16().collect();

    Some(NormalizedRoot {
        scope_with_slash,
        root_no_slash,
        root_no_slash_utf16,
    })
}

/// Build an Everything IPC query string scoping to `scope_with_slash` (must end with `\`).
/// Always used with `search_flags = 0` so Everything evaluates path scoping + inline modifiers.
pub fn build_everything_query(
    scope_with_slash: &str,
    pattern: &str,
    mode: EverythingMatchMode,
) -> String {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return format!("\"{scope_with_slash}\"");
    }

    match mode {
        EverythingMatchMode::Literal => {
            let term = quote_everything_term(trimmed);
            format!("\"{scope_with_slash}\" nopath:nowildcards:{term}")
        }
        EverythingMatchMode::Wildcard => {
            let term = quote_everything_term(trimmed);
            format!("\"{scope_with_slash}\" nopath:{term}")
        }
        EverythingMatchMode::Regex => {
            let escaped = escape_everything_regex(trimmed);
            format!("\"{scope_with_slash}\" nopath:regex:\"{escaped}\"")
        }
    }
}

/// Build an Everything IPC query string with fast RAM-only exclusions for `$RECYCLE.BIN` and
/// `System Volume Information` when protected OS items are hidden.
pub fn build_everything_query_filtered(
    scope_with_slash: &str,
    pattern: &str,
    mode: EverythingMatchMode,
    show_protected_system: bool,
) -> String {
    let base = build_everything_query(scope_with_slash, pattern, mode);
    if show_protected_system {
        base
    } else {
        format!(
            r#"{base} !"\$RECYCLE.BIN\" !"\System Volume Information\" !wfn:"$RECYCLE.BIN" !wfn:"System Volume Information""#
        )
    }
}

/// Fast name check for well-known Windows protected OS entries (defensive fallback if
/// `GetFileAttributesW` fails due to ACL restrictions).
pub fn is_known_protected_os_entry(rel_dir: &[u16], name: &[u16]) -> bool {
    let name_str = String::from_utf16_lossy(name);
    if is_known_protected_segment(&name_str) {
        return true;
    }
    if !rel_dir.is_empty() {
        let rel_str = String::from_utf16_lossy(rel_dir);
        for seg in rel_str.split('\\') {
            if is_known_protected_segment(seg) {
                return true;
            }
        }
    }
    false
}

fn is_known_protected_segment(seg: &str) -> bool {
    seg.eq_ignore_ascii_case("$RECYCLE.BIN")
        || seg.eq_ignore_ascii_case("System Volume Information")
        || seg.eq_ignore_ascii_case("desktop.ini")
        || seg.eq_ignore_ascii_case("NTUSER.DAT")
        || seg.eq_ignore_ascii_case("thumbs.db")
}

fn query_file_attrs_z(path_z: &[u16]) -> Option<u32> {
    let attrs = unsafe { GetFileAttributesW(PCWSTR(path_z.as_ptr())) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        None
    } else {
        Some(attrs)
    }
}

fn is_rel_dir_visible(
    root_ext_prefix: &[u16],
    rel_dir: &[u16],
    show_hidden: bool,
    show_protected_system: bool,
    cache: &mut HashMap<Vec<u16>, bool>,
    path_buf: &mut Vec<u16>,
) -> bool {
    if rel_dir.is_empty() {
        return true;
    }
    if let Some(&vis) = cache.get(rel_dir) {
        return vis;
    }
    // Check parent directory first recursively (cached per unique ancestor).
    let slash = b'\\' as u16;
    if let Some(last_slash) = rel_dir.iter().rposition(|&c| c == slash) {
        let parent = &rel_dir[..last_slash];
        if !is_rel_dir_visible(
            root_ext_prefix,
            parent,
            show_hidden,
            show_protected_system,
            cache,
            path_buf,
        ) {
            cache.insert(rel_dir.to_vec(), false);
            return false;
        }
    }
    path_buf.clear();
    path_buf.extend_from_slice(root_ext_prefix);
    path_buf.extend_from_slice(rel_dir);
    path_buf.push(0);

    let visible = match query_file_attrs_z(path_buf) {
        Some(attrs) => is_entry_visible(attrs, show_hidden, show_protected_system),
        None => show_protected_system || !is_known_protected_os_entry(&[], rel_dir),
    };
    cache.insert(rel_dir.to_vec(), visible);
    visible
}

fn filter_and_enrich_everything_items(
    items: Vec<EverythingItem>,
    root_ext_prefix: &[u16],
    show_hidden: bool,
    show_protected_system: bool,
    dir_vis_cache: &mut HashMap<Vec<u16>, bool>,
    path_buf: &mut Vec<u16>,
    cancel: &AtomicBool,
) -> Vec<EverythingItem> {
    // When both hidden and protected OS files are shown, no visibility filtering is needed,
    // so skip per-item synchronous GetFileAttributesW disk I/O to preserve RAM-index speed.
    if show_hidden && show_protected_system {
        return items
            .into_iter()
            .map(|mut item| {
                if item.attrs == 0 && item.is_dir {
                    item.attrs = FILE_ATTR_DIRECTORY;
                }
                item
            })
            .collect();
    }
    let mut out = Vec::with_capacity(items.len());
    for (i, mut item) in items.into_iter().enumerate() {
        if (i & 63) == 0 && cancel.load(Ordering::Relaxed) {
            break;
        }
        if !show_protected_system && is_known_protected_os_entry(&item.rel_dir, &item.name) {
            continue;
        }
        if !is_rel_dir_visible(
            root_ext_prefix,
            &item.rel_dir,
            show_hidden,
            show_protected_system,
            dir_vis_cache,
            path_buf,
        ) {
            continue;
        }
        path_buf.clear();
        path_buf.extend_from_slice(root_ext_prefix);
        if !item.rel_dir.is_empty() {
            path_buf.extend_from_slice(&item.rel_dir);
            path_buf.push(b'\\' as u16);
        }
        path_buf.extend_from_slice(&item.name);
        path_buf.push(0);

        let attrs = query_file_attrs_z(path_buf).unwrap_or(if item.is_dir {
            FILE_ATTR_DIRECTORY
        } else {
            0
        });
        if !is_entry_visible(attrs, show_hidden, show_protected_system) {
            continue;
        }
        item.attrs = attrs;
        out.push(item);
    }
    out
}

/// Build the Everything 1.4+1.5 compatible probe checking whether `root_no_slash` is indexed.
pub fn build_indexed_probe_query(root_no_slash: &str) -> String {
    format!("folder: path:wfn:\"{root_no_slash}\"")
}

/// Quote a literal or wildcard Everything term, escaping embedded `"` with `quot:`.
fn quote_everything_term(term: &str) -> String {
    if !term.contains('"') {
        return format!("\"{term}\"");
    }
    let mut out = String::with_capacity(term.len() + 8);
    let mut first = true;
    for part in term.split('"') {
        if !first {
            out.push_str("quot:");
        }
        first = false;
        if !part.is_empty() {
            out.push('"');
            out.push_str(part);
            out.push('"');
        }
    }
    out
}

/// Escape `"` inside an Everything `regex:"..."` term as `\x22` (valid PCRE for literal `"`).
fn escape_everything_regex(pattern: &str) -> String {
    if !pattern.contains('"') {
        return pattern.to_string();
    }
    pattern.replace('"', r"\x22")
}

#[allow(clippy::too_many_arguments)]
fn encode_query2_payload(
    reply_hwnd: u32,
    reply_token: u32,
    search_flags: u32,
    offset: u32,
    max_results: u32,
    request_flags: u32,
    sort_type: u32,
    search_str: &str,
) -> Vec<u8> {
    let header = EverythingIpcQuery2 {
        reply_hwnd,
        reply_copydata_message: reply_token,
        search_flags,
        offset,
        max_results,
        request_flags,
        sort_type,
    };
    let utf16_units = search_str.encode_utf16().count() + 1;
    let mut out = Vec::with_capacity(std::mem::size_of::<EverythingIpcQuery2>() + utf16_units * 2);
    out.extend_from_slice(&header.reply_hwnd.to_le_bytes());
    out.extend_from_slice(&header.reply_copydata_message.to_le_bytes());
    out.extend_from_slice(&header.search_flags.to_le_bytes());
    out.extend_from_slice(&header.offset.to_le_bytes());
    out.extend_from_slice(&header.max_results.to_le_bytes());
    out.extend_from_slice(&header.request_flags.to_le_bytes());
    out.extend_from_slice(&header.sort_type.to_le_bytes());
    for unit in search_str.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[derive(Clone, Copy, Debug)]
struct ReplyHeader {
    totitems: u32,
    numitems: u32,
    _offset: u32,
    request_flags: u32,
    _sort_type: u32,
}

#[derive(Debug)]
struct ParsedReply {
    totitems: u32,
    numitems: u32,
    items: Vec<EverythingItem>,
}

fn read_u32_le(buf: &[u8], cur: &mut usize) -> Result<u32, EverythingIpcError> {
    let end = cur
        .checked_add(4)
        .ok_or_else(|| EverythingIpcError::ProtocolError("Offset overflow reading u32".into()))?;
    if end > buf.len() {
        return Err(EverythingIpcError::ProtocolError(
            "Truncated Everything IPC buffer (u32)".into(),
        ));
    }
    let val = u32::from_le_bytes([buf[*cur], buf[*cur + 1], buf[*cur + 2], buf[*cur + 3]]);
    *cur = end;
    Ok(val)
}

fn read_u64_le(buf: &[u8], cur: &mut usize) -> Result<u64, EverythingIpcError> {
    let end = cur
        .checked_add(8)
        .ok_or_else(|| EverythingIpcError::ProtocolError("Offset overflow reading u64".into()))?;
    if end > buf.len() {
        return Err(EverythingIpcError::ProtocolError(
            "Truncated Everything IPC buffer (u64)".into(),
        ));
    }
    let val = u64::from_le_bytes([
        buf[*cur],
        buf[*cur + 1],
        buf[*cur + 2],
        buf[*cur + 3],
        buf[*cur + 4],
        buf[*cur + 5],
        buf[*cur + 6],
        buf[*cur + 7],
    ]);
    *cur = end;
    Ok(val)
}

fn read_i64_le(buf: &[u8], cur: &mut usize) -> Result<i64, EverythingIpcError> {
    Ok(read_u64_le(buf, cur)? as i64)
}

fn read_wide_string(buf: &[u8], cur: &mut usize) -> Result<Vec<u16>, EverythingIpcError> {
    let char_len = read_u32_le(buf, cur)? as usize;
    let total_units = char_len
        .checked_add(1)
        .ok_or_else(|| EverythingIpcError::ProtocolError("String length overflow".into()))?;
    let byte_len = total_units
        .checked_mul(2)
        .ok_or_else(|| EverythingIpcError::ProtocolError("String byte length overflow".into()))?;
    let end = cur
        .checked_add(byte_len)
        .ok_or_else(|| EverythingIpcError::ProtocolError("String end overflow".into()))?;
    if end > buf.len() {
        return Err(EverythingIpcError::ProtocolError(
            "Truncated Everything IPC buffer (UTF-16 string)".into(),
        ));
    }
    let mut out = Vec::with_capacity(char_len);
    for chunk in buf[*cur..*cur + char_len * 2].as_chunks::<2>().0 {
        out.push(u16::from_le_bytes(*chunk));
    }
    *cur = end;
    Ok(out)
}

fn skip_wide_string(buf: &[u8], cur: &mut usize) -> Result<(), EverythingIpcError> {
    let char_len = read_u32_le(buf, cur)? as usize;
    let byte_len = char_len
        .checked_add(1)
        .and_then(|u| u.checked_mul(2))
        .ok_or_else(|| EverythingIpcError::ProtocolError("Skipped string overflow".into()))?;
    let end = cur
        .checked_add(byte_len)
        .ok_or_else(|| EverythingIpcError::ProtocolError("Skipped string end overflow".into()))?;
    if end > buf.len() {
        return Err(EverythingIpcError::ProtocolError(
            "Truncated Everything IPC buffer (skipped string)".into(),
        ));
    }
    *cur = end;
    Ok(())
}

fn skip_bytes(buf: &[u8], cur: &mut usize, n: usize) -> Result<(), EverythingIpcError> {
    let end = cur
        .checked_add(n)
        .ok_or_else(|| EverythingIpcError::ProtocolError("Skip offset overflow".into()))?;
    if end > buf.len() {
        return Err(EverythingIpcError::ProtocolError(
            "Truncated Everything IPC buffer (fixed field)".into(),
        ));
    }
    *cur = end;
    Ok(())
}

fn parse_reply_header(buf: &[u8]) -> Result<ReplyHeader, EverythingIpcError> {
    if buf.len() < 20 {
        return Err(EverythingIpcError::ProtocolError(format!(
            "Everything IPC reply too short: {} bytes",
            buf.len()
        )));
    }
    let mut cur = 0;
    let totitems = read_u32_le(buf, &mut cur)?;
    let numitems = read_u32_le(buf, &mut cur)?;
    let offset = read_u32_le(buf, &mut cur)?;
    let request_flags = read_u32_le(buf, &mut cur)?;
    let sort_type = read_u32_le(buf, &mut cur)?;
    Ok(ReplyHeader {
        totitems,
        numitems,
        _offset: offset,
        request_flags,
        _sort_type: sort_type,
    })
}

/// Parse an `EVERYTHING_IPC_LIST2` wire buffer into structured items scoped under `root_no_slash`.
///
/// Fields are decoded strictly in ascending bit order of `header.request_flags` (the flags
/// Everything actually returned), using unaligned little-endian reads with full bounds checks.
fn parse_reply_list2(
    buf: &[u8],
    root_no_slash_utf16: &[u16],
) -> Result<ParsedReply, EverythingIpcError> {
    let header = parse_reply_header(buf)?;
    let numitems = header.numitems as usize;
    let items_table_bytes = numitems
        .checked_mul(8)
        .ok_or_else(|| EverythingIpcError::ProtocolError("Item table size overflow".into()))?;
    let data_region_start = 20usize
        .checked_add(items_table_bytes)
        .ok_or_else(|| EverythingIpcError::ProtocolError("Item table end overflow".into()))?;
    if data_region_start > buf.len() {
        return Err(EverythingIpcError::ProtocolError(
            "Truncated Everything IPC item table".into(),
        ));
    }

    let rflags = header.request_flags;
    let mut items = Vec::with_capacity(numitems);

    for i in 0..numitems {
        let mut entry_cur = 20 + i * 8;
        let flags = read_u32_le(buf, &mut entry_cur)?;
        let data_offset = read_u32_le(buf, &mut entry_cur)? as usize;

        if data_offset < data_region_start || data_offset > buf.len() {
            return Err(EverythingIpcError::ProtocolError(format!(
                "Out-of-bounds item data_offset {data_offset} (len {})",
                buf.len()
            )));
        }

        let mut cur = data_offset;
        let name = if (rflags & EVERYTHING_IPC_QUERY2_REQUEST_NAME) != 0 {
            read_wide_string(buf, &mut cur)?
        } else {
            Vec::new()
        };
        let path = if (rflags & EVERYTHING_IPC_QUERY2_REQUEST_PATH) != 0 {
            read_wide_string(buf, &mut cur)?
        } else {
            Vec::new()
        };
        if (rflags & EVERYTHING_IPC_QUERY2_REQUEST_FULL_PATH_AND_NAME) != 0 {
            skip_wide_string(buf, &mut cur)?;
        }
        if (rflags & EVERYTHING_IPC_QUERY2_REQUEST_EXTENSION) != 0 {
            skip_wide_string(buf, &mut cur)?;
        }
        let raw_size = if (rflags & EVERYTHING_IPC_QUERY2_REQUEST_SIZE) != 0 {
            read_i64_le(buf, &mut cur)?
        } else {
            0
        };
        if (rflags & EVERYTHING_IPC_QUERY2_REQUEST_DATE_CREATED) != 0 {
            skip_bytes(buf, &mut cur, 8)?;
        }
        let raw_mtime = if (rflags & EVERYTHING_IPC_QUERY2_REQUEST_DATE_MODIFIED) != 0 {
            read_u64_le(buf, &mut cur)?
        } else {
            0
        };
        if (rflags & EVERYTHING_IPC_QUERY2_REQUEST_DATE_ACCESSED) != 0 {
            skip_bytes(buf, &mut cur, 8)?;
        }
        if (rflags & EVERYTHING_IPC_QUERY2_REQUEST_ATTRIBUTES) != 0 {
            skip_bytes(buf, &mut cur, 4)?;
        }

        if name.is_empty() {
            continue;
        }
        let Some(rel_dir) = extract_rel_dir(&path, root_no_slash_utf16) else {
            continue;
        };

        let is_dir = (flags & EVERYTHING_IPC_FOLDER) != 0;
        let size = if is_dir || raw_size < 0 {
            0
        } else {
            raw_size as u64
        };
        let modified_ft = if raw_mtime == u64::MAX { 0 } else { raw_mtime };

        items.push(EverythingItem {
            name,
            rel_dir,
            is_dir,
            attrs: if is_dir { FILE_ATTR_DIRECTORY } else { 0 },
            size,
            modified_ft,
        });
    }

    Ok(ParsedReply {
        totitems: header.totitems,
        numitems: header.numitems,
        items,
    })
}

/// Compute the relative directory path of `item_path` under `root_no_slash` (case-insensitive).
///
/// Examples:
/// - `root_no_slash = "D:"`, `item_path = "D:"` -> `Some("")`
/// - `root_no_slash = "D:"`, `item_path = "D:\Sub\Deep"` -> `Some("Sub\Deep")`
/// - `root_no_slash = "C:\Foo"`, `item_path = "C:\FooBar"` -> `None` (sibling prefix rejected)
pub fn extract_rel_dir(item_path: &[u16], root_no_slash: &[u16]) -> Option<Vec<u16>> {
    // Strip any stray trailing backslash on `item_path` defensively.
    let mut path = item_path;
    while path.last() == Some(&(b'\\' as u16)) {
        path = &path[..path.len() - 1];
    }

    if path.len() < root_no_slash.len() {
        return None;
    }

    let prefix = &path[..root_no_slash.len()];
    if !wide_eq_ignore_case(prefix, root_no_slash) {
        return None;
    }

    if path.len() == root_no_slash.len() {
        return Some(Vec::new());
    }

    if path[root_no_slash.len()] != b'\\' as u16 {
        return None;
    }

    Some(path[root_no_slash.len() + 1..].to_vec())
}

fn wide_eq_ignore_case(a: &[u16], b: &[u16]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    if a.iter().all(|&c| c < 128) && b.iter().all(|&c| c < 128) {
        return a
            .iter()
            .zip(b.iter())
            .all(|(&x, &y)| (x as u8).eq_ignore_ascii_case(&(y as u8)));
    }
    String::from_utf16_lossy(a).to_lowercase() == String::from_utf16_lossy(b).to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_u16(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn from_u16(v: &[u16]) -> String {
        String::from_utf16_lossy(v)
    }

    #[test]
    fn normalize_fs_root_handles_drive_roots_subdirs_unc_and_rejects_virtual() {
        let d = normalize_fs_root(&WidePath::from_str_lossless(r"D:\")).unwrap();
        assert_eq!(d.scope_with_slash, r"D:\");
        assert_eq!(d.root_no_slash, "D:");

        let sub =
            normalize_fs_root(&WidePath::from_str_lossless(r"C:\Users\Alex\Projects\")).unwrap();
        assert_eq!(sub.scope_with_slash, r"C:\Users\Alex\Projects\");
        assert_eq!(sub.root_no_slash, r"C:\Users\Alex\Projects");

        let ext = normalize_fs_root(&WidePath::from_str_lossless(r"\\?\D:\Photos")).unwrap();
        assert_eq!(ext.scope_with_slash, r"D:\Photos\");
        assert_eq!(ext.root_no_slash, r"D:\Photos");

        let unc = normalize_fs_root(&WidePath::from_str_lossless(r"\\?\UNC\nas\media\")).unwrap();
        assert_eq!(unc.scope_with_slash, r"\\nas\media\");
        assert_eq!(unc.root_no_slash, r"\\nas\media");

        assert!(normalize_fs_root(&WidePath::from_str_lossless("")).is_none());
        assert!(normalize_fs_root(&WidePath::from_str_lossless("This PC")).is_none());
        assert!(normalize_fs_root(&WidePath::from_str_lossless(r"\\serveronly")).is_none());
        assert!(normalize_fs_root(&WidePath::from_str_lossless("C:\\Bad\"Quote")).is_none());
    }

    #[test]
    fn build_query_escapes_literal_wildcard_regex_and_quotes() {
        assert_eq!(
            build_everything_query(r"D:\", "", EverythingMatchMode::Literal),
            r#""D:\""#
        );
        assert_eq!(
            build_everything_query(r"D:\", "a | b ! c", EverythingMatchMode::Literal),
            r#""D:\" nopath:nowildcards:"a | b ! c""#
        );
        assert_eq!(
            build_everything_query(r"C:\My Docs\", "*.png", EverythingMatchMode::Wildcard),
            r#""C:\My Docs\" nopath:"*.png""#
        );
        assert_eq!(
            build_everything_query(r"C:\My Docs\", "foo\"bar", EverythingMatchMode::Literal),
            r#""C:\My Docs\" nopath:nowildcards:"foo"quot:"bar""#
        );
        assert_eq!(
            build_everything_query(
                r"C:\My Docs\",
                r#"^err_"(\d+)\.log$"#,
                EverythingMatchMode::Regex
            ),
            r#""C:\My Docs\" nopath:regex:"^err_\x22(\d+)\.log$""#
        );
        assert_eq!(build_indexed_probe_query("D:"), r#"folder: path:wfn:"D:""#);
        assert_eq!(
            build_indexed_probe_query(r"C:\Users\Foo"),
            r#"folder: path:wfn:"C:\Users\Foo""#
        );
    }

    #[test]
    fn extract_rel_dir_handles_drive_roots_case_unicode_and_rejects_siblings() {
        let root_d = to_u16("D:");
        assert_eq!(extract_rel_dir(&to_u16("D:"), &root_d), Some(Vec::new()));
        assert_eq!(extract_rel_dir(&to_u16("d:"), &root_d), Some(Vec::new()));
        assert_eq!(
            extract_rel_dir(&to_u16(r"d:\Sub\Deep"), &root_d).map(|v| from_u16(&v)),
            Some(r"Sub\Deep".to_string())
        );
        assert_eq!(extract_rel_dir(&to_u16(r"E:\Sub"), &root_d), None);

        let root_foo = to_u16(r"C:\Users\Café\Foo");
        assert_eq!(
            extract_rel_dir(&to_u16(r"c:\users\café\foo"), &root_foo),
            Some(Vec::new())
        );
        assert_eq!(
            extract_rel_dir(&to_u16(r"c:\users\café\foo\Bar\Baz"), &root_foo).map(|v| from_u16(&v)),
            Some(r"Bar\Baz".to_string())
        );
        // Must reject sibling directory with shared prefix!
        assert_eq!(
            extract_rel_dir(&to_u16(r"C:\Users\Café\FooBar"), &root_foo),
            None
        );
        assert_eq!(
            extract_rel_dir(&to_u16(r"C:\Users\Café\FooBar\Sub"), &root_foo),
            None
        );
    }

    /// Helper to synthesize a valid `EVERYTHING_IPC_LIST2` binary buffer for unit tests.
    fn build_mock_list2(
        totitems: u32,
        offset: u32,
        rflags: u32,
        entries: &[(u32, &str, &str, i64, u64)],
    ) -> Vec<u8> {
        let numitems = entries.len() as u32;
        let data_start = 20 + entries.len() * 8;
        let mut item_table = Vec::with_capacity(entries.len() * 8);
        let mut data_blob = Vec::new();

        for &(flags, name, path, size, mtime) in entries {
            let item_offset = (data_start + data_blob.len()) as u32;
            item_table.extend_from_slice(&flags.to_le_bytes());
            item_table.extend_from_slice(&item_offset.to_le_bytes());

            if (rflags & EVERYTHING_IPC_QUERY2_REQUEST_NAME) != 0 {
                let u16s = to_u16(name);
                data_blob.extend_from_slice(&(u16s.len() as u32).to_le_bytes());
                for c in u16s {
                    data_blob.extend_from_slice(&c.to_le_bytes());
                }
                data_blob.extend_from_slice(&0u16.to_le_bytes());
            }
            if (rflags & EVERYTHING_IPC_QUERY2_REQUEST_PATH) != 0 {
                let u16s = to_u16(path);
                data_blob.extend_from_slice(&(u16s.len() as u32).to_le_bytes());
                for c in u16s {
                    data_blob.extend_from_slice(&c.to_le_bytes());
                }
                data_blob.extend_from_slice(&0u16.to_le_bytes());
            }
            if (rflags & EVERYTHING_IPC_QUERY2_REQUEST_EXTENSION) != 0 {
                data_blob.extend_from_slice(&0u32.to_le_bytes());
                data_blob.extend_from_slice(&0u16.to_le_bytes());
            }
            if (rflags & EVERYTHING_IPC_QUERY2_REQUEST_SIZE) != 0 {
                data_blob.extend_from_slice(&size.to_le_bytes());
            }
            if (rflags & EVERYTHING_IPC_QUERY2_REQUEST_DATE_CREATED) != 0 {
                data_blob.extend_from_slice(&0u64.to_le_bytes());
            }
            if (rflags & EVERYTHING_IPC_QUERY2_REQUEST_DATE_MODIFIED) != 0 {
                data_blob.extend_from_slice(&mtime.to_le_bytes());
            }
        }

        let mut buf = Vec::with_capacity(data_start + data_blob.len());
        buf.extend_from_slice(&totitems.to_le_bytes());
        buf.extend_from_slice(&numitems.to_le_bytes());
        buf.extend_from_slice(&offset.to_le_bytes());
        buf.extend_from_slice(&rflags.to_le_bytes());
        buf.extend_from_slice(&EVERYTHING_IPC_SORT_NAME_ASCENDING.to_le_bytes());
        buf.extend_from_slice(&item_table);
        buf.extend_from_slice(&data_blob);
        buf
    }

    #[test]
    fn parse_reply_list2_decodes_items_zeroes_folder_sizes_clamps_sentinels_and_filters_scope() {
        let rflags = REQUEST_FLAGS_FAST
            | EVERYTHING_IPC_QUERY2_REQUEST_EXTENSION
            | EVERYTHING_IPC_QUERY2_REQUEST_DATE_CREATED;
        let buf = build_mock_list2(
            42,
            0,
            rflags,
            &[
                // Root file on D:\ (path is "D:")
                (0, "photo.png", "D:", 12_345, 134_000_000_000),
                // Folder with Everything 1.5 cumulative folder size -> must zero to 0
                (
                    EVERYTHING_IPC_FOLDER,
                    "Screenshots",
                    r"D:\Backup",
                    999_999,
                    134_111_111_111,
                ),
                // File with unknown size (-1) and unknown mtime (u64::MAX) -> clamped to 0
                (0, "unknown.bin", r"d:\sub\deep", -1, u64::MAX),
                // Out-of-scope item (different drive) -> defensively dropped
                (0, "other.png", r"E:\Elsewhere", 100, 100),
            ],
        );

        let parsed = parse_reply_list2(&buf, &to_u16("D:")).unwrap();
        assert_eq!(parsed.totitems, 42);
        assert_eq!(parsed.numitems, 4);
        assert_eq!(parsed.items.len(), 3);

        assert_eq!(from_u16(&parsed.items[0].name), "photo.png");
        assert_eq!(from_u16(&parsed.items[0].rel_dir), "");
        assert!(!parsed.items[0].is_dir);
        assert_eq!(parsed.items[0].size, 12_345);
        assert_eq!(parsed.items[0].modified_ft, 134_000_000_000);

        assert_eq!(from_u16(&parsed.items[1].name), "Screenshots");
        assert_eq!(from_u16(&parsed.items[1].rel_dir), "Backup");
        assert!(parsed.items[1].is_dir);
        assert_eq!(parsed.items[1].size, 0);
        assert_eq!(parsed.items[1].modified_ft, 134_111_111_111);

        assert_eq!(from_u16(&parsed.items[2].name), "unknown.bin");
        assert_eq!(from_u16(&parsed.items[2].rel_dir), r"sub\deep");
        assert!(!parsed.items[2].is_dir);
        assert_eq!(parsed.items[2].size, 0);
        assert_eq!(parsed.items[2].modified_ft, 0);
    }

    #[test]
    fn parse_reply_list2_rejects_corrupt_or_truncated_buffers() {
        // Header too short
        assert!(matches!(
            parse_reply_list2(&[0u8; 12], &to_u16("D:")),
            Err(EverythingIpcError::ProtocolError(_))
        ));

        // Claims 10 items but buffer ends right after header
        let mut bad_count = vec![0u8; 20];
        bad_count[4..8].copy_from_slice(&10u32.to_le_bytes());
        assert!(matches!(
            parse_reply_list2(&bad_count, &to_u16("D:")),
            Err(EverythingIpcError::ProtocolError(_))
        ));

        // Valid buffer truncated mid-string
        let valid = build_mock_list2(
            1,
            0,
            REQUEST_FLAGS_FAST,
            &[(0, "Cargo.toml", r"C:\Repo", 100, 200)],
        );
        let truncated = &valid[..valid.len() - 5];
        assert!(matches!(
            parse_reply_list2(truncated, &to_u16(r"C:\Repo")),
            Err(EverythingIpcError::ProtocolError(_))
        ));

        // Out-of-bounds item data_offset pointing into header
        let mut bad_offset = valid.clone();
        bad_offset[24..28].copy_from_slice(&4u32.to_le_bytes());
        assert!(matches!(
            parse_reply_list2(&bad_offset, &to_u16(r"C:\Repo")),
            Err(EverythingIpcError::ProtocolError(_))
        ));
    }

    #[test]
    fn disabled_mode_short_circuits_without_ipc() {
        let mut client = EverythingIpcClient::new();
        let query = EverythingQuery {
            root_dir: WidePath::from_str_lossless(r"C:\"),
            pattern: "*.rs".to_string(),
            mode: EverythingMatchMode::Wildcard,
            max_results: 100,
            page_size: 50,
            show_hidden: false,
            show_protected_system: false,
        };
        let cancel = AtomicBool::new(false);
        let err = client
            .search_streaming(EverythingMode::Disabled, &query, &cancel, |_| true)
            .unwrap_err();
        assert_eq!(err, EverythingIpcError::Disabled);

        let filtered =
            build_everything_query_filtered(r"C:\", "*.txt", EverythingMatchMode::Wildcard, false);
        assert!(filtered.contains("$RECYCLE.BIN"));
        assert!(filtered.contains("System Volume Information"));
        assert!(is_known_protected_os_entry(
            &to_u16(r"$RECYCLE.BIN\S-1"),
            &to_u16("a.txt")
        ));
        assert!(is_known_protected_os_entry(&[], &to_u16("desktop.ini")));
        assert!(!is_known_protected_os_entry(
            &to_u16("Docs"),
            &to_u16("notes.txt")
        ));
    }

    #[test]
    fn live_everything_ipc_smoke_if_running() {
        if find_ready_everything_window().is_err() {
            return;
        }
        let manifest_dir = WidePath::from_str_lossless(env!("CARGO_MANIFEST_DIR"));
        let mut client = EverythingIpcClient::new();
        let cancel = AtomicBool::new(false);

        // 1. Wildcard subfolder search for *.toml
        let mut found_toml = Vec::new();
        let res = client.search_streaming(
            EverythingMode::Auto,
            &EverythingQuery {
                root_dir: manifest_dir.clone(),
                pattern: "*.toml".to_string(),
                mode: EverythingMatchMode::Wildcard,
                max_results: 50,
                page_size: 10,
                show_hidden: false,
                show_protected_system: false,
            },
            &cancel,
            |batch| {
                assert!(batch.total_matches >= batch.items.len() as u32);
                let _ = batch.offset;
                for item in batch.items {
                    found_toml.push((from_u16(&item.rel_dir), from_u16(&item.name), item.is_dir));
                }
                true
            },
        );
        match res {
            Ok(summary) => {
                assert!(summary.returned >= 1);
                assert!(
                    found_toml
                        .iter()
                        .any(|(rd, name, is_dir)| rd.is_empty() && name == "Cargo.toml" && !is_dir)
                );
            }
            Err(EverythingIpcError::UnindexedPath) => {
                // Repo lives on an unindexed volume/folder — still valid fallback behavior.
                return;
            }
            Err(e) => panic!("Unexpected Everything IPC error on manifest dir: {e:?}"),
        }

        // 2. Regex subfolder search for ^everything\.rs$
        let mut found_ev = Vec::new();
        let summary = match client.search_streaming(
            EverythingMode::Auto,
            &EverythingQuery {
                root_dir: manifest_dir,
                pattern: r"^everything\.rs$".to_string(),
                mode: EverythingMatchMode::Regex,
                max_results: 10,
                page_size: 10,
                show_hidden: false,
                show_protected_system: false,
            },
            &cancel,
            |batch| {
                for item in batch.items {
                    found_ev.push((from_u16(&item.rel_dir), from_u16(&item.name)));
                }
                true
            },
        ) {
            Ok(s) => s,
            Err(EverythingIpcError::DbNotReady) => return,
            Err(e) => panic!("regex query should succeed: {e:?}"),
        };
        assert_eq!(summary.returned, 1);
        assert_eq!(
            found_ev,
            vec![(r"src\shell".to_string(), "everything.rs".to_string())]
        );

        // 3. Unindexed/nonexistent folder returns UnindexedPath (triggers FS fallback)
        let unindexed = client.search_streaming(
            EverythingMode::Auto,
            &EverythingQuery {
                root_dir: WidePath::from_str_lossless(r"C:\__lc_definitely_unindexed_99999__"),
                pattern: "*.rs".to_string(),
                mode: EverythingMatchMode::Wildcard,
                max_results: 10,
                page_size: 10,
                show_hidden: false,
                show_protected_system: false,
            },
            &cancel,
            |_| true,
        );
        assert_eq!(unindexed, Err(EverythingIpcError::UnindexedPath));
    }
}
