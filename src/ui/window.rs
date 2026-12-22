use crate::fs::archive::{
    ArchiveError, ArchiveFormat, archive_stem, is_archive_path, join_inner_path,
    unique_archive_destination, unique_extract_subfolder,
};
use crate::fs::drives::{
    DRIVE_REMOTE, DRIVE_SPACE_CACHE_TTL, DriveInfo, KnownFolderSeed, default_startup_downloads,
    default_user_profile, disconnect_network_drive, drive_space_cache_expired, eject_allowed,
    invalidate_drive_space_cache, merge_drive_lists, query_default_pinned_folders,
    same_drive_letter, set_drive_volume_label,
};
use crate::fs::enum_dir::ReadEvent;
use crate::fs::fake_provider::FakeMode;
use crate::fs::recycle_bin::{
    open_recycle_bin_in_explorer, open_recycle_bin_properties, open_recycle_item_properties_sta,
    try_open_recycle_item_properties_direct,
};
use crate::fs::thumbs::{
    THUMB_EDGE, THUMB_SLOT_CAP, is_cloud_or_offline_attrs, shell_thumbnail_candidate,
};
use crate::fs::watcher::DirWatcher;
use crate::jobs::{
    AddressProbeResult, ArchiveTempIntent, IconCache, JobEvent, JobRuntime, SearchEvent,
    SearchTask, WM_APP_WAKE,
};
use crate::metrics::{MetricsSink, qpc_now};
use crate::model::commands::{
    Command, CommandEligibility, capture_all_recycle_items, capture_conflict_free_selection,
    capture_recycle_selection, capture_selection, capture_this_pc_selection,
};
use crate::model::entry::{
    DirSnapshot, EntryKey, RecycleItemMeta, StorageLimits, is_entry_visible,
};
use crate::model::filter::{
    CompiledQuery, ProjectionInputs, ProjectionStats, build_projection_query,
    build_projection_range_query, filter_sorted_indices_query, prune_selected_keys_to_visible,
    should_filter_cached_inline,
};
use crate::model::location::{Location, WidePath, eq_ignore_ascii_case_u16, parse_address_input};
use crate::model::picker::{
    PickerCandidate, PickerSourceKind, build_candidates, build_command_reference, filter_and_rank,
    filter_command_reference,
};
use crate::model::sort::{
    SortColumn, SortDirection, SortSpec, default_direction_for_column, sort_indices,
};
use crate::model::tab::{
    ClosedTabRecord, CommittedView, FocusRegion, InPlaceRefreshState, InactiveViewCache,
    MAX_CLOSED_TABS, MAX_HISTORY_SELECTION_KEYS, NavError, PendingNav, PendingReveal,
    SearchBackend, TabState,
};
use crate::model::undo::{
    MAX_UNDO_FILE_CONTENT_BYTES, PendingUndoTransition, UndoOp, UndoStack, read_bounded_file_bytes,
    verify_undo_identity, write_new_file_exclusive,
};
use crate::settings::{
    DirtyFields, EverythingMode, FolderViewMode, PinEntry, Settings, SettingsSaver,
    center_and_clamp_dialog, clamp_rect_to_monitor, clear_folder_sort, get_folder_sort,
    load_settings, notice_with_error, set_folder_sort,
};
use crate::shell::clipboard::{
    ClipboardCut, ClipboardFiles, clear_pasted_cut,
    copy_unicode_text_to_clipboard as clipboard_copy_unicode_text, has_clipboard_files,
    notify_ole_paste_succeeded, read_clipboard_files, validate_transfer_targets,
    write_clipboard_files,
};
use crate::shell::columns::{
    BuiltinColumn, COL_ATTRIBUTES, COL_DATE_ACCESSED, COL_DATE_CREATED, COL_DATE_MODIFIED,
    COL_EXTENSION, COL_FOLDER, COL_NAME, COL_SIZE, COL_TYPE, ColumnDescriptor,
    builtin_column_descriptors, enumerate_os_column_descriptors, normalize_details_columns,
    reorder_details_columns, resolve_descriptor_by_canonical,
};
use crate::shell::companions::{
    CompanionApp, default_open_companion, file_ext_lower, is_drive_root,
    is_lightframe_folder_allowed, is_lightframe_image_ext, is_lightpad_candidate_path,
    launch_companion, resolve_companion_exe,
};
use crate::shell::default_explorer::{
    MAIN_WND_CLASS_NAME, PROP_IS_BENCH_OR_TEST, decode_external_open_copydata,
    decode_unpin_copydata, inspect_default_explorer_status,
};
use crate::shell::dnd::{
    DropAction, DropPayload, LcDropTarget, SimpleDropTarget, TreeDropOutcome, TreeDropTarget,
    TreeDropTargetKind, execute_link_drop, start_shell_drag,
};
use crate::shell::everything::{launch_everything_for_dir_with_query, resolve_everything_exe};
use crate::shell::file_ops::{
    FileIdentity, UndoRefusal, capture_file_identity, capture_file_stamp,
    check_listed_recycle_safety, compute_relative_path, create_new_folder, create_new_text_file,
    create_shortcut_lnk, extension_changed, is_shortcut_file, open_multi_shell_properties,
    open_shell_context_menu, open_shell_properties, open_terminal_at, open_with_default_verb,
    open_with_dialog, rename_item_safe, rename_stem_selection, run_as_administrator,
    show_in_file_explorer, suggest_unique_folder_name, validate_entry_name,
};
use crate::shell::ops_sta::{
    ChosenItems, ConflictPrompt, ElevatedFailure, ElevatedVerb, InFlightOpsSnapshot, ItemOutcome,
    ItemStatus, LockedFilePrompt, LockedFileResolution, OpsStaHost, RecycleVetoPrompt, StepCheck,
    TransferControl, WM_APP_OPS_CONFLICT, WM_APP_OPS_DONE, WM_APP_OPS_LOCKED, WriteVerb,
    execute_elevated_file_op, normalize_conflict_path, should_acknowledge_ole_move,
};
use crate::shell::transfer::format_transfer_bytes;
use crate::ui::accessibility::announce;
use crate::ui::chrome::{
    ChromeLayout, ChromeTarget, StatusBarContext, filter_cue_for_location,
    format_chrome_button_accessible_name, middle_click_folder_location, next_enabled_chrome_index,
};
use crate::ui::columns_dialog::show_choose_details_dialog;
use crate::ui::default_explorer_dialog::show_default_explorer_dialog;
use crate::ui::dpi::DpiMetrics;
use crate::ui::listview::{
    ActiveColumn, ActiveColumnKind, IDC_LISTVIEW, ListViewController, SelectionSyncPlan,
    apply_column_widths, apply_sort_header, apply_virtual_count_and_selection,
    build_selection_only_plan, build_selection_sync_plan, format_total_size_human,
    shell_prop_batch_is_current, thumb_cache_key,
};
use crate::ui::message_dialog::{
    MessageButtons, MessageDialogOptions, MessageIcon, MessageResult, show_message_dialog_palette,
};
use crate::ui::multi_rename_dialog::{MultiRenameItem, show_multi_rename_dialog};
use crate::ui::picker_dialog::{PickerDialogMode, PickerDisplayItem, show_folder_picker};
use crate::ui::popup_menu::{
    AppIconCache, AppIconSlot, MenuTone, PopupMenuEntry, PopupMenuItem, PopupSubmenu,
    show_popup_menu,
};
use crate::ui::properties_dialog::{PropertiesDialogAction, show_properties_dialog};
use crate::ui::quicklook::{
    QuickLookWindow, WM_APP_QUICKLOOK_CLOSE, WM_APP_QUICKLOOK_OPEN, WM_APP_QUICKLOOK_STEP,
};
use crate::ui::theme::{
    Palette, ThemeKind, ThemeResources, apply_control_theme, apply_immersive_dark_titlebar,
    load_app_icon,
};
use crate::ui::this_pc_view::{
    THIS_PC_ACT_ACTIVATE, THIS_PC_ACT_CLEAR_SELECT, THIS_PC_ACT_CONTEXT_SELECT, THIS_PC_ACT_EJECT,
    THIS_PC_ACT_EXTEND_FOCUS, THIS_PC_ACT_MIDDLE_OPEN, THIS_PC_ACT_MOVE_FOCUS,
    THIS_PC_ACT_RANGE_SELECT, THIS_PC_ACT_SELECT_ALL, THIS_PC_ACT_SELECT_SINGLE,
    THIS_PC_ACT_TOGGLE_SELECT, ThisPcDriveItem, ThisPcView, WM_APP_THIS_PC,
};
use crate::ui::transfer_dialog::{TransferProgressWindow, show_conflict_dialog};
use crate::ui::treeview::{
    IDC_TREEVIEW, TreeDropZone, TreeNodeKind, TreeViewController, apply_pin_folder_drop,
    compute_pin_reorder,
};
use crate::ui::update_dialog::show_update_dialog;
use crate::update::{self, UpdateChannel, UpdateInfo};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC,
    DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect,
    GetDC, GetTextMetricsW, HBITMAP, HDC, HFONT, HGDIOBJ, InvalidateRect, MONITOR_DEFAULTTONEAREST,
    MonitorFromRect, PAINTSTRUCT, ReleaseDC, SRCCOPY, ScreenToClient, SelectObject, SetBkMode,
    SetTextColor, SetViewportOrgEx, TEXTMETRICW, TRANSPARENT, UpdateWindow,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, GetFileAttributesW, INVALID_FILE_ATTRIBUTES,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, IDataObject};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, COPYDATASTRUCT, RemoveClipboardFormatListener,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{DROPEFFECT_MOVE, RegisterDragDrop, RevokeDragDrop};
use windows::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows::Win32::UI::Accessibility::NotifyWinEvent;
use windows::Win32::UI::Controls::{
    HDI_ORDER, HDN_BEGINDRAG, HDN_ENDDRAG, HDN_ENDTRACKW, LVHITTESTINFO, LVHT_ONITEMLABEL,
    LVIR_LABEL, LVIS_FOCUSED, LVIS_SELECTED, LVM_ENSUREVISIBLE, LVM_GETHEADER, LVM_GETITEMSTATE,
    LVM_GETSELECTEDCOUNT, LVM_GETSUBITEMRECT, LVM_HITTEST, LVM_SUBITEMHITTEST, LVN_BEGINDRAG,
    LVN_COLUMNCLICK, LVN_ENDSCROLL, LVN_GETDISPINFOW, LVN_ITEMACTIVATE, LVN_ITEMCHANGED,
    LVN_ODCACHEHINT, LVN_ODFINDITEMW, LVN_ODSTATECHANGED, NM_CLICK, NM_CUSTOMDRAW, NM_RCLICK,
    NMHDR, NMHEADERW, NMITEMACTIVATE, NMLISTVIEW, NMLVCACHEHINT, NMLVCUSTOMDRAW, NMLVDISPINFOW,
    NMLVFINDITEMW, NMLVODSTATECHANGE, NMTREEVIEWW, NMTVCUSTOMDRAW, TOOLTIPS_CLASSW, TTF_SUBCLASS,
    TTM_ADDTOOLW, TTM_DELTOOLW, TTM_NEWTOOLRECTW, TTM_UPDATETIPTEXTW, TTTOOLINFOW, TVC_BYMOUSE,
    TVHITTESTINFO, TVHT_ONITEMBUTTON, TVM_HITTEST, TVN_BEGINDRAGW, TVN_ITEMEXPANDEDW,
    TVN_ITEMEXPANDINGW, TVN_SELCHANGEDW,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetDoubleClickTime, GetFocus, GetKeyState, IsWindowEnabled, ReleaseCapture, SetCapture,
    SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ADD, VK_APPS, VK_BACK, VK_CONTROL,
    VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F2, VK_F3, VK_F5, VK_F6, VK_F10, VK_HOME,
    VK_LEFT, VK_MENU, VK_NEXT, VK_NUMLOCK, VK_OEM_2, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT,
    VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::{
    FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog,
    SHACF_FILESYS_DIRS, SHAutoComplete, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BN_CLICKED, CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW,
    DefWindowProcW, EN_CHANGE, GWLP_USERDATA, GetClientRect, GetCursorPos, GetForegroundWindow,
    GetMessagePos, GetSystemMetrics, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, HMENU, HWND_TOP, IDC_ARROW, IDC_SIZEWE, IsChild,
    IsIconic, IsWindow, IsZoomed, KillTimer, LoadCursorW, PostMessageW, PostQuitMessage,
    RegisterClassExW, RemovePropW, SIZE_MAXIMIZED, SIZE_RESTORED, SM_CXDRAG, SM_CYBORDER,
    SM_CYDRAG, SW_HIDE, SW_MAXIMIZE, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOZORDER, SWP_SHOWWINDOW, SendMessageW, SetCursor, SetForegroundWindow,
    SetPropW, SetTimer, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
    WINDOWPLACEMENT, WM_ACTIVATE, WM_APP, WM_CAPTURECHANGED, WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU,
    WM_COPYDATA, WM_CREATE, WM_CTLCOLOREDIT, WM_DESTROY, WM_DPICHANGED, WM_ENDSESSION,
    WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONUP, WM_MOUSEMOVE, WM_NOTIFY, WM_PAINT, WM_QUERYENDSESSION, WM_RBUTTONDOWN,
    WM_SETCURSOR, WM_SETFOCUS, WM_SETTINGCHANGE, WM_SIZE, WM_SYSCOLORCHANGE, WM_THEMECHANGED,
    WM_XBUTTONUP, WNDCLASSEXW, WPF_RESTORETOMAXIMIZED, WS_BORDER, WS_CHILD, WS_CLIPCHILDREN,
    WS_CLIPSIBLINGS, WS_EX_CONTROLPARENT, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_TABSTOP,
    WS_VISIBLE,
};
use windows::core::{PCWSTR, PWSTR, w};

const EM_SETSEL_MSG: u32 = 0x00B1;
const EM_SETMARGINS_MSG: u32 = 0x00D3;
#[cfg(test)]
const EM_POSFROMCHAR_MSG: u32 = 0x00D6;
const EC_LEFTMARGIN: usize = 0x0001;
const EC_RIGHTMARGIN: usize = 0x0002;
const EM_SETCUEBANNER_MSG: u32 = 0x1501;

const IDC_EDIT_ADDRESS: usize = 2010;
const IDC_EDIT_FILTER: usize = 2011;
const IDC_EDIT_INLINE: usize = 2012;
const IDC_BTN_OVERLAY_PRIMARY: usize = 2020;
const IDC_BTN_OVERLAY_SECONDARY: usize = 2021;
const WM_CLIPBOARDUPDATE_MSG: u32 = 0x031D;
const WM_APP_DEFER_INIT: u32 = WM_APP + 15;
const WM_APP_UPDATE_RESULT: u32 = WM_APP + 16;
const WM_APP_UPDATE_INSTALLED: u32 = WM_APP + 17;
const WM_APP_DRAIN_DEFERRED: u32 = WM_APP + 18;
const WM_APP_JUMPLIST: u32 = WM_APP + 19;
const WM_APP_UNPIN: u32 = WM_APP + 20;
const WM_APP_SAVE_SETTINGS: u32 = WM_APP + 21;
/// `wParam` of `WM_APP_SAVE_SETTINGS` when the background save keeps failing.
const SETTINGS_SAVE_FAILED: usize = 1;
/// How long closing or updating the app may wait for a slow disk to take the settings.
const SETTINGS_FLUSH_TIMEOUT: Duration = Duration::from_secs(3);
/// The same when the Windows session ends. Windows takes a window for hung after 5 seconds.
const SESSION_END_FLUSH_TIMEOUT: Duration = Duration::from_secs(2);

const SHUTDOWN_BLOCK_REASON: PCWSTR = w!("A file operation is still running.");

const MAX_RECENT_DESTINATIONS: usize = 32;

const IDT_PENDING_OVERLAY: usize = 1;
const IDT_FILTER_DEBOUNCE: usize = 2;
const IDT_BENCH_STEP: usize = 3;
const IDT_BENCH_EXIT: usize = 4;
const IDT_DEFER_INIT: usize = 5;
const IDT_TRANSFER_SHOW: usize = 6;
const IDT_CLICK_RENAME: usize = 7;
const IDT_DRIVE_SPACE_REFRESH: usize = 8;
const IDT_DRAG_TAB_HOVER: usize = 9;
const IDT_REFRESH_DUE: usize = 10;
/// After a load, the next refresh for a change on disk waits this many times as long as the load
/// took, so a folder that keeps changing cannot keep the disk and processor busy.
const REFRESH_WAIT_FACTOR: u32 = 4;
const REFRESH_WAIT_MAX: Duration = Duration::from_secs(30);
/// Marks the background jobs of a tab's off-screen refresh, so that they and the jobs of the
/// visible view never cancel each other or get mixed up.
const REFRESH_JOB_BIT: u64 = 1 << 63;
const DRAG_TAB_HOVER_MS: u32 = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragTabHoverAction {
    Keep,
    Start(u64),
    Cancel,
}

fn resolve_drag_tab_hover_transition(
    current_pending: Option<u64>,
    hovered_tab: Option<(usize, u64)>,
    active_tab_idx: usize,
) -> DragTabHoverAction {
    match hovered_tab {
        Some((idx, tab_id)) if idx != active_tab_idx => {
            if current_pending == Some(tab_id) {
                DragTabHoverAction::Keep
            } else {
                DragTabHoverAction::Start(tab_id)
            }
        }
        _ => {
            if current_pending.is_some() {
                DragTabHoverAction::Cancel
            } else {
                DragTabHoverAction::Keep
            }
        }
    }
}

const IDM_BASE_ELIDED: u32 = 10_000;
const IDM_BASE_TAB: u32 = 11_000;
const IDM_SORT_NAME: u32 = 12_001;
const IDM_SORT_DATE: u32 = 12_002;
const IDM_SORT_TYPE: u32 = 12_003;
const IDM_SORT_SIZE: u32 = 12_004;
const IDM_SORT_ASC: u32 = 12_005;
const IDM_SORT_DESC: u32 = 12_006;
const IDM_SORT_REMEMBER: u32 = 12_007;
const IDM_SORT_RESET: u32 = 12_008;
const IDM_SORT_FOLDER: u32 = 12_009;
const IDM_SORT_CREATED: u32 = 12_010;
const IDM_SORT_ACCESSED: u32 = 12_011;
const IDM_SORT_ATTRS: u32 = 12_012;
const IDM_SORT_EXT: u32 = 12_013;
const IDM_COL_SIZE_ONE: u32 = 12_501;
const IDM_COL_SIZE_ALL: u32 = 12_502;
const IDM_COL_MORE: u32 = 12_503;
const IDM_COL_TOGGLE_BASE: u32 = 12_600;
const IDM_VIEW_NAVPANE: u32 = 12_101;
const IDM_VIEW_HIDDEN: u32 = 12_102;
const IDM_VIEW_COMPACT: u32 = 12_103;
const IDM_VIEW_DETAILS: u32 = 12_104;
const IDM_VIEW_LIST: u32 = 12_105;
const IDM_VIEW_SMALL: u32 = 12_106;
const IDM_VIEW_THUMBS: u32 = 12_107;
const IDM_CMD_EJECT: u32 = 12_257;
const IDM_CMD_NEWFOLDER: u32 = 12_201;
const IDM_CMD_CUT: u32 = 12_202;
const IDM_CMD_COPY: u32 = 12_203;
const IDM_CMD_PASTE: u32 = 12_204;
const IDM_CMD_RENAME: u32 = 12_205;
const IDM_CMD_DELETE: u32 = 12_206;
const IDM_CMD_REFRESH: u32 = 12_207;
const IDM_CMD_FORWARD: u32 = 12_208;
const IDM_CMD_OPEN: u32 = 12_209;
const IDM_CMD_OPEN_TAB: u32 = 12_210;
const IDM_CMD_OPEN_WIN: u32 = 12_211;
const IDM_CMD_PIN: u32 = 12_212;
const IDM_CMD_COPYPATH: u32 = 12_213;
const IDM_CMD_PROPS: u32 = 12_214;
const IDM_CMD_PIN_FOCUSED: u32 = 12_215;
const IDM_CMD_EVERYTHING: u32 = 12_216;
const IDM_CMD_EV_CHOOSE: u32 = 12_217;
const IDM_CMD_EV_AUTO: u32 = 12_218;
const IDM_CMD_EV_DISABLE: u32 = 12_219;
const IDM_CMD_CLEAR_FILTER: u32 = 12_220;
const IDM_CMD_ABOUT: u32 = 12_221;
const IDM_CMD_LIGHTPAD: u32 = 12_222;
const IDM_CMD_LIGHTFRAME: u32 = 12_223;
const IDM_CMD_LP_CONFIG: u32 = 12_224;
const IDM_CMD_LF_CONFIG: u32 = 12_225;
const IDM_CMD_LP_AUTO: u32 = 12_226;
const IDM_CMD_LP_CHOOSE: u32 = 12_227;
const IDM_CMD_LP_DISABLE: u32 = 12_228;
const IDM_CMD_LF_AUTO: u32 = 12_229;
const IDM_CMD_LF_CHOOSE: u32 = 12_230;
const IDM_CMD_LF_DISABLE: u32 = 12_231;
const IDM_CMD_UPDATE_CHECK: u32 = 12_240;
const IDM_CMD_UPDATE_INSTALL: u32 = 12_241;
const IDM_CMD_CHANNEL_STABLE: u32 = 12_242;
const IDM_CMD_CHANNEL_PREVIEW: u32 = 12_243;
const IDM_CMD_MOVE_TO: u32 = 12_250;
const IDM_CMD_COPY_TO: u32 = 12_251;
const IDM_CMD_OPEN_WITH: u32 = 12_252;
const IDM_CMD_COPY_REL_PATH: u32 = 12_253;
const IDM_CMD_OPEN_TERMINAL: u32 = 12_254;
const IDM_CMD_SHOW_EXPLORER: u32 = 12_255;
const IDM_CMD_DEFAULT_EXPLORER: u32 = 12_256;
const IDM_CMD_COMMAND_PALETTE: u32 = 12_258;
const IDM_FILTER_SUBFOLDERS: u32 = 12_260;
const IDM_FILTER_REGEX: u32 = 12_261;
const IDM_FILTER_EVERYTHING_IDX: u32 = 12_262;
const IDM_CMD_OPEN_FILE_LOCATION: u32 = 12_263;
const IDM_PIN_OPEN: u32 = 12_301;
const IDM_PIN_OPEN_TAB: u32 = 12_302;
const IDM_PIN_REMOVE: u32 = 12_303;
const IDM_PIN_MOVE_UP: u32 = 12_304;
const IDM_PIN_MOVE_DOWN: u32 = 12_305;
const IDM_TREE_OPEN: u32 = 12_310;
const IDM_TREE_OPEN_TAB: u32 = 12_311;
const IDM_TREE_OPEN_WIN: u32 = 12_312;
const IDM_TREE_PIN_TOGGLE: u32 = 12_313;
const IDM_TREE_LIGHTFRAME: u32 = 12_314;
const IDM_TREE_PROPS: u32 = 12_315;
const IDM_TREE_COPY_PATH: u32 = 12_316;
const IDM_TREE_OPEN_TERMINAL: u32 = 12_317;
const IDM_TREE_SHOW_EXPLORER: u32 = 12_318;
const IDM_TREE_EVERYTHING: u32 = 12_319;
const IDM_TREE_EMPTY_RECYCLE: u32 = 12_320;
const IDM_CMD_RECYCLE_RESTORE: u32 = 12_321;
const IDM_CMD_RECYCLE_RESTORE_ALL: u32 = 12_322;
const IDM_CMD_RECYCLE_DELETE: u32 = 12_323;
const IDM_CMD_RECYCLE_EMPTY: u32 = 12_324;
const IDM_CMD_QUICKLOOK: u32 = 12_325;
const IDM_CMD_COMPRESS_ZIP: u32 = 12_326;
const IDM_CMD_COMPRESS_7Z: u32 = 12_327;
const IDM_CMD_EXTRACT_HERE: u32 = 12_328;
const IDM_CMD_EXTRACT_SUBFOLDER: u32 = 12_329;
const IDM_CMD_EXTRACT_TO: u32 = 12_330;
const IDM_CMD_WIN_PROPS: u32 = 12_331;
const IDM_CMD_SHELL_MORE: u32 = 12_332;
const IDM_CMD_RUN_AS_ADMIN: u32 = 12_333;
const IDM_CMD_NEW_TEXT_FILE: u32 = 12_334;
const IDM_CMD_CREATE_SHORTCUT: u32 = 12_335;
const IDM_CMD_PASTE_INTO: u32 = 12_336;
const IDM_CMD_PASTE_SHORTCUT: u32 = 12_337;
const IDM_CMD_DISCONNECT_DRIVE: u32 = 12_338;
const IDM_CMD_COPY_NAMES: u32 = 12_339;
const IDM_CMD_QUICK_DUPLICATE: u32 = 12_340;
const IDM_CMD_UNDO: u32 = 12_341;
const IDM_CMD_REDO: u32 = 12_342;
const IDM_VIEW_PROTECTED_OS: u32 = 12_343;
const IDM_VIEW_SYNC_TREE: u32 = 12_344;
const IDM_VIEW_CONFIRM_RECYCLE: u32 = 12_345;
const IDM_VIEW_REOPEN_TABS: u32 = 12_346;
const IDM_CMD_FOLDER_SIZES: u32 = 12_347;
const IDM_CMD_INVERT_SEL: u32 = 12_348;
const IDM_CMD_SELECT_PATTERN: u32 = 12_349;
const IDM_CMD_MULTI_RENAME: u32 = 12_350;
const IDM_CMD_RECYCLE_BIN_PROPS: u32 = 12_351;
const IDM_CMD_RUN: u32 = 12_352;
const IDM_TAB_DUPLICATE: u32 = 12_401;
const IDM_TAB_CLOSE: u32 = 12_402;
const IDM_TAB_CLOSE_OTHERS: u32 = 12_403;
const IDM_TAB_CLOSE_RIGHT: u32 = 12_404;
const IDM_TAB_REOPEN: u32 = 12_405;
const IDM_TAB_COPY_PATH: u32 = 12_406;
const IDM_BREAD_OPEN_TAB: u32 = 12_410;
const IDM_BREAD_COPY_PATH: u32 = 12_411;
const IDM_BREAD_OPEN_TERMINAL: u32 = 12_412;
const IDM_DRAG_COPY: u32 = 12_420;
const IDM_DRAG_MOVE: u32 = 12_421;
const IDM_DRAG_LINK: u32 = 12_422;
const IDM_RECENT_OP_BASE: u32 = 12_450;
const IDM_RECENT_OP_CLEAR: u32 = 12_479;
const MAX_RECENT_OP_HISTORY: usize = 20;
const MAX_RECENT_OP_REVEAL_KEYS: usize = 64;
const MAX_RECENT_OP_DETAIL_CHARS: usize = 2048;
const IDM_BASE_BREAD_CHILD: u32 = 13_000;

const EVENT_OBJECT_NAMECHANGE_ID: u32 = 0x800C;
const OBJID_CLIENT_ID: i32 = -4;
const WM_MOUSELEAVE_MSG: u32 = 0x02A3;
const WM_APPCOMMAND_MSG: u32 = 0x0319;
const APPCOMMAND_BROWSER_BACKWARD: usize = 1;
const APPCOMMAND_BROWSER_FORWARD: usize = 2;
const EN_KILLFOCUS_CODE: u32 = 0x0200;

/// The tabs of the window that installed an update.
#[derive(Clone, Default)]
pub struct RelaunchTabs {
    pub tabs: Vec<Location>,
    pub active: usize,
}

#[derive(Clone)]
pub struct LaunchOptions {
    pub initial_location: Option<Location>,
    pub select_entry: Option<EntryKey>,
    pub limits: StorageLimits,
    pub fake_mode: Option<FakeMode>,
    pub bench_actions: Vec<String>,
    pub bench_exit_after_settled_ms: Option<u32>,
    pub metrics: Option<Arc<MetricsSink>>,
    pub settings_override: Option<PathBuf>,
    pub theme_override: Option<ThemeKind>,
    pub size_override: Option<(i32, i32)>,
    pub relaunch_tabs: RelaunchTabs,
    pub shell_integrations: bool,
}

impl LaunchOptions {
    fn is_bench_or_test_session(&self) -> bool {
        let default_limits = StorageLimits::default();
        !self.bench_actions.is_empty()
            || self.bench_exit_after_settled_ms.is_some()
            || self.metrics.is_some()
            || self.settings_override.is_some()
            || self.fake_mode.is_some()
            || self.theme_override.is_some()
            || self.size_override.is_some()
            || self.limits.max_entries != default_limits.max_entries
            || self.limits.max_bytes != default_limits.max_bytes
    }

    /// A bench or test session may only use a settings file it was given.
    fn may_use_settings_file(&self) -> bool {
        self.settings_override.is_some() || !self.is_bench_or_test_session()
    }

    /// Settings, the file to save them to, and a notice for the user. Without a
    /// file the session runs on defaults: the user's real settings are neither
    /// read, which keeps results reproducible, nor written.
    fn load_session_settings(&self) -> (Settings, Option<PathBuf>, Option<String>) {
        if !self.may_use_settings_file() {
            return (Settings::default(), None, None);
        }
        let loaded = load_settings(self.settings_override.clone());
        (loaded.settings, Some(loaded.path), loaded.notice)
    }
}

#[derive(Clone)]
enum InlineEditMode {
    NewFolder {
        dir: WidePath,
    },
    RenameVolume {
        root: WidePath,
    },
    Rename {
        dir: WidePath,
        old_name_u16: Vec<u16>,
        is_dir: bool,
        expected_id: Option<FileIdentity>,
        ordered_keys: Vec<EntryKey>,
        current_pos: usize,
        sel_cycle: u8,
    },
}

#[derive(Clone, Copy, Debug)]
struct TabDragState {
    source_idx: usize,
    start_x: i32,
    dragging: bool,
    drop_idx: usize,
}

#[derive(Clone, Copy, Debug)]
struct PinDragState {
    source_idx: usize,
    drop_slot: usize,
}

#[derive(Clone, Debug)]
struct RecentOpRecord {
    summary: String,
    detail: String,
    reveal_target: Option<(WidePath, Vec<EntryKey>)>,
    has_issues: bool,
}

#[derive(Default, Debug)]
struct RecentOpHistory {
    entries: VecDeque<RecentOpRecord>,
}

impl RecentOpHistory {
    fn push(
        &mut self,
        summary: String,
        detail: String,
        reveal_target: Option<(WidePath, Vec<EntryKey>)>,
        has_issues: bool,
    ) {
        let bounded_detail = if detail.chars().count() > MAX_RECENT_OP_DETAIL_CHARS {
            let mut s: String = detail.chars().take(MAX_RECENT_OP_DETAIL_CHARS).collect();
            s.push('…');
            s
        } else {
            detail
        };
        let bounded_reveal = reveal_target.map(|(dir, mut keys)| {
            if keys.len() > MAX_RECENT_OP_REVEAL_KEYS {
                keys.truncate(MAX_RECENT_OP_REVEAL_KEYS);
            }
            (dir, keys)
        });
        self.entries.push_front(RecentOpRecord {
            summary,
            detail: bounded_detail,
            reveal_target: bounded_reveal,
            has_issues,
        });
        while self.entries.len() > MAX_RECENT_OP_HISTORY {
            self.entries.pop_back();
        }
    }

    fn entries(&self) -> &VecDeque<RecentOpRecord> {
        &self.entries
    }

    fn get(&self, idx: usize) -> Option<&RecentOpRecord> {
        self.entries.get(idx)
    }

    fn clear(&mut self) {
        self.entries.clear();
    }
}

#[derive(Clone, Debug, PartialEq)]
struct PendingClickRename {
    row: usize,
    key: EntryKey,
    down_pt: POINT,
    armed: bool,
}

#[allow(clippy::too_many_arguments)]
fn evaluate_click_rename_arm(
    down_item: Option<(usize, EntryKey, bool)>,
    selected_count: usize,
    sole_selected_matches: bool,
    can_rename: bool,
    is_fs_path: bool,
    focus_in_list: bool,
    inline_active: bool,
    in_modal: bool,
    modifiers_down: bool,
) -> Option<(usize, EntryKey)> {
    if inline_active || in_modal || !focus_in_list || modifiers_down || !can_rename || !is_fs_path {
        return None;
    }
    if selected_count != 1 || !sole_selected_matches {
        return None;
    }
    let (row, key, is_on_label) = down_item?;
    if !is_on_label {
        return None;
    }
    Some((row, key))
}

#[allow(clippy::too_many_arguments)]
fn should_arm_click_rename_on_nm_click(
    pending: &PendingClickRename,
    click_item: i32,
    click_pt: POINT,
    drag_cx: i32,
    drag_cy: i32,
    focus_in_list: bool,
    selected_count: usize,
    sole_selected_matches: bool,
) -> bool {
    !pending.armed
        && click_item >= 0
        && click_item as usize == pending.row
        && (click_pt.x - pending.down_pt.x).abs() <= drag_cx.max(4)
        && (click_pt.y - pending.down_pt.y).abs() <= drag_cy.max(4)
        && focus_in_list
        && selected_count == 1
        && sole_selected_matches
}

#[derive(Clone)]
struct CapturedTransferSources {
    sources: Vec<WidePath>,
    items: ChosenItems,
}

#[derive(Clone)]
enum PopupKind {
    Elided,
    TabOverflow,
    Sort,
    View,
    Filter,
    MoreOrList,
    EverythingConfig,
    LightPadConfig,
    LightFrameConfig,
    TreePin(usize),
    TreeNode(Location),
    TabContext(usize),
    BreadcrumbContext(Location),
    BreadcrumbChildren(Vec<Location>),
    ColumnHeader {
        clicked_col: Option<usize>,
        quick_cols: Vec<String>,
    },
    RightDrag(DropPayload),
}

/// Files that were cut or dragged, and what is left to do once all of them were moved.
#[derive(Default)]
struct PastedCut {
    /// The program that offered them, which wants to know.
    source: Option<IDataObject>,
    /// What to clear from the clipboard.
    clipboard: Option<ClipboardCut>,
}

#[derive(Clone)]
struct PendingOpMeta {
    sources: Vec<WidePath>,
    dest: Option<WidePath>,
    suppress_undo: bool,
    undo_transition: Option<PendingUndoTransition>,
    /// For an operation that gives items other names.
    kept_selection: Option<KeptSelection>,
}

/// What was selected in the active tab when an operation started. A refresh that shows the changes
/// before the operation reports back drops the old names from the selection.
#[derive(Clone)]
struct KeptSelection {
    tab_id: u64,
    location: Location,
    selected: HashSet<EntryKey>,
    focused: Option<EntryKey>,
}

#[derive(Clone, Default)]
struct PendingLvSync {
    count: usize,
    invalidate: bool,
    reset_scroll: bool,
    sort: Option<SortSpec>,
    selection: Option<SelectionSyncPlan>,
}

#[derive(Clone)]
struct PendingChildLayout {
    col_widths: Vec<i32>,
    lv_rect: RECT,
    tree_rect: Option<RECT>,
    addr_rect: Option<RECT>,
    filter_rect: Option<RECT>,
    overlay_primary_rect: RECT,
    overlay_secondary_rect: RECT,
    filter_cue: String,
    buttons_for_tips: Vec<(RECT, &'static str)>,
}

/// A new listing of the active tab's folder, read and sorted while the old list stays usable.
struct OffScreenRefresh {
    tab_id: u64,
    generation: u64,
    started: Instant,
    snapshot: Arc<DirSnapshot>,
    projected_for: Option<ProjectionInputs>,
    /// Counts the projection requests. Only the answer to the last one is used.
    projection: u64,
    reveal: Option<PendingReveal>,
    by_user: bool,
    show_status: bool,
    changed_again: bool,
    rerun_now: bool,
}

#[derive(Default)]
struct PendingWinSync {
    title: Option<String>,
    address_edit_text: Option<String>,
    lv_sync: Option<PendingLvSync>,
    lv_visible: Option<bool>,
    this_pc_visible: Option<bool>,
    overlay_primary: Option<(String, bool)>,
    overlay_secondary: Option<(String, bool)>,
    layout: Option<PendingChildLayout>,
    focus_target: Option<HWND>,
    inline_show: Option<(RECT, String, usize, usize)>,
    inline_hide: bool,
    repaint_main: bool,
    /// Only the bars above the list, or only the status bar.
    repaint_top_bars: bool,
    repaint_status_bar: bool,
    repaint_lv: bool,
    repaint_this_pc: bool,
    repaint_tv: bool,
    repaint_filter: bool,
    force_update_window: bool,
    close_quicklook: Option<QuickLookWindow>,
    close_transfer_win: Option<TransferProgressWindow>,
}

impl PendingWinSync {
    /// Whether the list control is about to get the model's selection. Until then its rows may be
    /// those of another list, so its selection events say nothing about the model.
    fn replaces_selection(&self) -> bool {
        self.lv_sync
            .as_ref()
            .is_some_and(|sync| sync.selection.is_some())
    }

    fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.address_edit_text.is_none()
            && self.lv_sync.is_none()
            && self.lv_visible.is_none()
            && self.this_pc_visible.is_none()
            && self.overlay_primary.is_none()
            && self.overlay_secondary.is_none()
            && self.layout.is_none()
            && self.focus_target.is_none()
            && self.inline_show.is_none()
            && !self.inline_hide
            && !self.repaint_main
            && !self.repaint_top_bars
            && !self.repaint_status_bar
            && !self.repaint_lv
            && !self.repaint_this_pc
            && !self.repaint_tv
            && !self.repaint_filter
            && !self.force_update_window
            && self.close_quicklook.is_none()
            && self.close_transfer_win.is_none()
    }
}

struct UpdateCheckEvent {
    manual: bool,
    channel: UpdateChannel,
    result: Result<Option<UpdateInfo>, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LinkOpenIn {
    /// Also opens a shortcut that does not lead to a folder, as a file.
    ThisTab,
    NewTab,
    NewWindow,
}

/// A shortcut the user opened, whose target is being looked up.
struct PendingLinkOpen {
    probe_gen: u64,
    link: WidePath,
    how: LinkOpenIn,
    /// What had the focus, to notice that the user has moved on to something else.
    focused: Option<WidePath>,
    address_editing: bool,
}

enum DeferredUiAction {
    PopupMenu {
        items: Vec<PopupMenuEntry>,
        pt: POINT,
        kind: PopupKind,
        pin_path: Option<WidePath>,
    },
    MessageInfo {
        title: String,
        msg: String,
    },
    MessageInfoCopyable {
        title: String,
        msg: String,
        copy_text: String,
    },
    MessageError {
        title: String,
        msg: String,
    },
    OperationSummary {
        title: String,
        heading: String,
        body: String,
        details: Option<String>,
        icon: MessageIcon,
        copy_text: Option<String>,
    },
    ConfirmRecycle {
        sources: Vec<WidePath>,
        folder_name: String,
    },
    ConfirmPermanentDelete {
        sources: Vec<WidePath>,
        folder_name: String,
        reason: Option<String>,
        /// Set when the question follows a delete that was not recycled, not a direct command.
        veto: Option<RecycleVetoPrompt>,
    },
    ConfirmExtRename {
        dir: WidePath,
        old_name_u16: Vec<u16>,
        new_name: String,
        expected_id: Option<FileIdentity>,
    },
    ConfirmCloseWhileBusy,
    OpenQuickLook {
        target: WidePath,
        is_dir: bool,
        label: &'static str,
    },
    ShowChooseDetails,
    ReorderDetailsColumns(Vec<String>),
    StartDrag(Vec<WidePath>),
    PickEverythingExe,
    PickCompanionExe(CompanionApp),
    ShowProperties(WidePath),
    ShowPropertiesMulti(Vec<WidePath>),
    ShowDriveProperties(WidePath),
    ShowRecycleItemProperties(RecycleItemMeta),
    ShowRecycleBinProperties,
    OpenShellMoreOptions {
        paths: Vec<WidePath>,
        pt: POINT,
    },
    RunAsAdmin(WidePath),
    DisconnectDrive(WidePath),
    ConfirmUpdate(UpdateInfo),
    ResolveTransferConflict(Arc<TransferControl>, ConflictPrompt),
    ResolveLockedFile(Arc<TransferControl>, LockedFilePrompt),
    ConfirmElevatedRetry {
        verb: ElevatedVerb,
        sources: Vec<WidePath>,
        dest: Option<WidePath>,
        detail: String,
    },
    MultiRename {
        dir: WidePath,
        items: Vec<MultiRenameItem>,
        existing_names: Vec<String>,
    },
    SelectByPattern,
    ArchivePasswordPrompt {
        archive: WidePath,
        inner_paths: Vec<String>,
        intent: ArchiveTempIntent,
        /// The Quick Look request that needs the password.
        request: u64,
        wrong_prev: bool,
    },
    ArchiveExtractPasswordPrompt {
        sources: Vec<WidePath>,
        destination: WidePath,
        wrong_prev: bool,
    },
    ShowFolderPicker {
        mode: PickerDialogMode,
        captured: Option<CapturedTransferSources>,
    },
    OpenWithDialog(WidePath),
    OpenFileViaShell(WidePath),
    OpenTerminalHere(WidePath),
    ShowInExplorer {
        path: WidePath,
        select_item: bool,
    },
    ConfigureDefaultExplorer,
    ConfirmEject(WidePath),
    ConfirmDeleteFromRecycle {
        sources: Vec<WidePath>,
    },
    ConfirmEmptyRecycleBin {
        summary: Option<(u64, u64)>,
    },
    OpenRecycleBinInExplorer,
    PickExtractFolder {
        archive: WidePath,
        inner_filter: Vec<String>,
    },
    ShowRecentOpDetail {
        summary: String,
        detail: String,
        reveal_target: Option<(WidePath, Vec<EntryKey>)>,
    },
    OpenCommandPalette,
}

struct WindowInner {
    hwnd: HWND,
    dpi: DpiMetrics,
    theme: ThemeResources,
    theme_override: Option<ThemeKind>,
    listview: ListViewController,
    this_pc_view: ThisPcView,
    treeview: TreeViewController,
    tooltip: HWND,
    tooltip_count: usize,
    edit_address: HWND,
    edit_filter: HWND,
    edit_inline: HWND,
    btn_overlay_primary: HWND,
    btn_overlay_secondary: HWND,
    chrome: ChromeLayout,
    hover_target: Option<ChromeTarget>,
    pressed_target: Option<ChromeTarget>,
    focused_chrome_idx: Option<usize>,
    last_focused_child: Option<HWND>,
    address_editing: bool,
    inline_mode: Option<InlineEditMode>,
    pending_click_rename: Option<PendingClickRename>,
    in_modal_prompt: bool,
    list_view_intended_visible: bool,
    this_pc_intended_visible: bool,
    this_pc_anchor_row: Option<usize>,
    narrow_filter_swapped: bool,
    drawer_open: bool,
    dragging_splitter: bool,
    splitter_rect: RECT,
    tree_rect: RECT,
    list_rect: RECT,
    tabs: Vec<TabState>,
    active_tab: usize,
    next_tab_id: u64,
    inactive_cache: InactiveViewCache,
    closed_tabs: VecDeque<ClosedTabRecord>,
    recent_destinations: VecDeque<WidePath>,
    recent_ops: RecentOpHistory,
    last_transfer_reveal: Option<(WidePath, Vec<EntryKey>)>,
    pending_transfer_dest: Option<(u64, WidePath)>,
    status_action_label: Option<String>,
    scroll_top_visible: bool,
    tab_drag: Option<TabDragState>,
    pin_drag: Option<PinDragState>,
    drag_hover_tab_id: Option<u64>,
    next_probe_gen: u64,
    pending_probes: HashMap<u64, u64>,
    link_open: Option<PendingLinkOpen>,
    /// Navigations of reopened tabs, by tab. If one fails, the nearest folder left is opened.
    reopened: HashMap<u64, u64>,
    icon_cache: IconCache,
    jobs: Rc<JobRuntime>,
    ops_sta: Option<Arc<OpsStaHost>>,
    transfer_win: Option<TransferProgressWindow>,
    quicklook: Option<QuickLookWindow>,
    /// Where the files of each move that is queued or running came from, by operation.
    pasted_cuts: HashMap<u64, PastedCut>,
    /// The ones whose files were all moved, for `finish_pasted_cuts`.
    moved_cuts: Vec<PastedCut>,
    close_after_ops: bool,
    self_clipboard_write: bool,
    clipboard_listener_registered: bool,
    drop_registered: bool,
    tree_drop_registered: bool,
    this_pc_drop_registered: bool,
    main_drop_registered: bool,
    defer_init_done: bool,
    undo_stack: UndoStack,
    /// Operations up to this ID are not recorded for Undo. See `finish_elevated_op`.
    no_undo_through: u64,
    folder_sizes: HashMap<u64, HashMap<EntryKey, u64>>,
    archive_passwords: HashMap<String, String>,
    pending_op_meta: HashMap<u64, PendingOpMeta>,
    watcher: Option<DirWatcher>,
    watched_dir: Option<WidePath>,
    breadcrumb_req_gen: u64,
    breadcrumb_cancel: Option<Arc<AtomicBool>>,
    limits: StorageLimits,
    fake_mode: Option<FakeMode>,
    fake_target: Option<Location>,
    proj_pending: bool,
    /// The refresh being prepared for the active tab. Its list stays in use until the swap.
    refresh: Option<OffScreenRefresh>,
    refresh_generation: u64,
    /// Tab, navigation and start time of the last load that streams into the list.
    load_started: Option<(u64, u64, Instant)>,
    /// Tab, and when its next refresh for a change on disk may start.
    refresh_not_before: Option<(u64, Instant)>,
    metrics: Option<Arc<MetricsSink>>,
    settings: Settings,
    /// Saves to the settings file in the background. `None` when the session must not save.
    settings_saver: Option<Rc<SettingsSaver>>,
    /// The settings file given with `--test-settings`.
    settings_override: Option<PathBuf>,
    /// Changes not yet handed to `settings_saver`, which keeps them until they are on disk.
    dirty_settings: DirtyFields,
    settings_save_posted: bool,
    cut_paths: HashSet<Vec<u16>>,
    suppress_edit_change: bool,
    bench_actions: Vec<String>,
    bench_cursor: usize,
    bench_exit_after_settled_ms: Option<u32>,
    window_active: bool,
    placement_ready: bool,
    everything_available: Option<bool>,
    lightpad_available: Option<bool>,
    lightframe_available: Option<bool>,
    companion_icons: AppIconCache,
    checking_update: bool,
    installing_update: bool,
    available_update: Option<UpdateInfo>,
    update_events: Arc<Mutex<VecDeque<UpdateCheckEvent>>>,
    install_events: Arc<Mutex<VecDeque<Result<PathBuf, String>>>>,
    status_banner_notice: Option<String>,
    deferred_ui: Option<DeferredUiAction>,
    pending_sync: PendingWinSync,
    drives: Vec<DriveInfo>,
    drive_space_timer_armed: bool,
    shell_integrations: bool,
    pending_unpin_paths: Vec<WidePath>,
    jump_list_posted: bool,
    jump_list_again: bool,
    jump_list_at: Option<Instant>,
    eject_busy: bool,
    thumb_pending: HashSet<String>,
    thumb_failed: HashSet<String>,
    column_catalog: Vec<ColumnDescriptor>,
    column_catalog_loaded: bool,
    shell_prop_pending: HashSet<String>,
}

pub struct AppWindow {
    hwnd: HWND,
    state: Rc<RefCell<WindowInner>>,
}

impl AppWindow {
    pub fn create_and_show(opts: LaunchOptions) -> Result<Self, String> {
        let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).map_err(|e| e.to_string())?.into() };
        let class_name: Vec<u16> = format!("{MAIN_WND_CLASS_NAME}\0").encode_utf16().collect();

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(main_wnd_proc),
            hInstance: hinst,
            hIcon: load_app_icon(false),
            hIconSm: load_app_icon(true),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        unsafe {
            RegisterClassExW(&wc);
        }

        let (mut settings, settings_path, settings_notice) = opts.load_session_settings();

        let title_w: Vec<u16> = format!("LightCommander v{}\0", env!("CARGO_PKG_VERSION"))
            .encode_utf16()
            .collect();
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_CONTROLPARENT,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                1080,
                570,
                None,
                None,
                Some(hinst),
                None,
            )
            .map_err(|e| format!("CreateWindowExW failed: {e}"))?
        };
        let settings_saver = match settings_path {
            Some(path) if opts.bench_exit_after_settled_ms.is_none() => {
                let hwnd_raw = hwnd.0 as isize;
                let saver = SettingsSaver::start(path, settings.clone(), move || unsafe {
                    let hwnd = HWND(hwnd_raw as *mut _);
                    let _ = PostMessageW(
                        Some(hwnd),
                        WM_APP_SAVE_SETTINGS,
                        WPARAM(SETTINGS_SAVE_FAILED),
                        LPARAM(0),
                    );
                })?;
                Some(Rc::new(saver))
            }
            _ => None,
        };

        let startup_dpi_val = if settings.placement.x != i32::MIN && opts.size_override.is_none() {
            let probe = RECT {
                left: settings.placement.x,
                top: settings.placement.y,
                right: settings.placement.x + settings.placement.width.max(480),
                bottom: settings.placement.y + settings.placement.height.max(306),
            };
            unsafe {
                let hmon = MonitorFromRect(&probe, MONITOR_DEFAULTTONEAREST);
                let mut dx = 96u32;
                let mut dy = 96u32;
                if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx > 0 {
                    dx
                } else {
                    DpiMetrics::for_hwnd(hwnd, settings.compact_rows, false).dpi
                }
            }
        } else {
            DpiMetrics::for_hwnd(hwnd, settings.compact_rows, false).dpi
        };
        let dpi = DpiMetrics::from_dpi(startup_dpi_val, settings.compact_rows, false);
        let (win_w, win_h, has_pos, pos_x, pos_y) = if let Some((sw, sh)) = opts.size_override {
            (dpi.scale(sw), dpi.scale(sh), false, 0, 0)
        } else if settings.placement.x != i32::MIN {
            let (cx, cy, cw, ch) = clamp_rect_to_monitor(
                settings.placement.x,
                settings.placement.y,
                dpi.scale(settings.placement.width),
                dpi.scale(settings.placement.height),
            );
            (cw, ch, true, cx, cy)
        } else {
            (dpi.scale(1080), dpi.scale(570), false, 0, 0)
        };

        unsafe {
            let flags = if has_pos {
                SWP_NOZORDER | SWP_NOACTIVATE
            } else {
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE
            };
            let _ = SetWindowPos(hwnd, None, pos_x, pos_y, win_w, win_h, flags);
        }

        let palette = match opts.theme_override {
            Some(ThemeKind::Dark) => Palette::dark(),
            Some(ThemeKind::Light) => Palette::light(),
            Some(ThemeKind::HighContrast) => Palette::high_contrast(),
            None => Palette::detect(),
        };
        apply_immersive_dark_titlebar(hwnd, &palette);
        let theme = ThemeResources::new(palette, dpi.dpi);

        let jobs = JobRuntime::start(hwnd, opts.metrics.clone());
        let is_bench_or_test_session = opts.is_bench_or_test_session();
        // An update did not close the tabs by the user's choice, so they come back whatever the
        // setting for reopening tabs says.
        let RelaunchTabs {
            tabs: relaunch_tabs,
            active: relaunch_active,
        } = opts.relaunch_tabs;
        let restored_tabs: Vec<Location> =
            if opts.initial_location.is_none() && !relaunch_tabs.is_empty() {
                relaunch_tabs
            } else if opts.initial_location.is_none()
                && !is_bench_or_test_session
                && settings.reopen_previous_tabs
                && !settings.last_session_tabs.is_empty()
            {
                settings
                    .last_session_tabs
                    .iter()
                    .filter_map(|raw| parse_address_input(raw, None).ok())
                    .collect()
            } else {
                Vec::new()
            };
        let (initial_loc, extra_startup_tabs) = if !restored_tabs.is_empty() {
            let mut it = restored_tabs.into_iter();
            let first = it.next().unwrap();
            (first, it.collect::<Vec<_>>())
        } else {
            (resolve_startup_location(opts.initial_location), Vec::new())
        };
        let fake_target = if opts.fake_mode.is_some() {
            Some(initial_loc.clone())
        } else {
            None
        };
        let initial_tab = TabState::new(
            1,
            initial_loc.clone(),
            settings.default_sort,
            settings.show_hidden,
        );

        let mut listview = ListViewController::create(hwnd, hinst, dpi.row_h, dpi.dpi);
        listview.set_view_mode(settings.view_mode, dpi.dpi);
        listview.apply_theme(&theme);
        let this_pc_view = ThisPcView::create(hwnd, hinst, theme.palette, dpi.dpi);
        show_hwnd(this_pc_view.hwnd, false);
        let mut treeview = TreeViewController::create(hwnd, hinst, dpi.row_h, dpi.dpi);
        treeview.set_visibility(settings.show_hidden, settings.show_protected_system);
        treeview.apply_theme(&theme, dpi.row_h);
        if !settings.pins.is_empty() {
            treeview.set_pins(&settings.pins);
        }

        let edit_address = create_edit(hwnd, hinst, IDC_EDIT_ADDRESS, false);
        let edit_filter = create_edit(hwnd, hinst, IDC_EDIT_FILTER, true);
        let edit_inline = create_inline_edit(hwnd, hinst, IDC_EDIT_INLINE);
        let btn_overlay_primary = create_btn(hwnd, hinst, IDC_BTN_OVERLAY_PRIMARY, "Cancel");
        let btn_overlay_secondary = create_btn(hwnd, hinst, IDC_BTN_OVERLAY_SECONDARY, "Retry");
        let tooltip = create_tooltip(hwnd, hinst);

        unsafe {
            let _ = SHAutoComplete(edit_address, SHACF_FILESYS_DIRS);
        }
        let use_dark_ctrls = theme.palette.kind == ThemeKind::Dark;
        let is_hc = theme.palette.kind == ThemeKind::HighContrast;
        for h in [
            edit_address,
            edit_filter,
            edit_inline,
            btn_overlay_primary,
            btn_overlay_secondary,
        ] {
            if !is_hc {
                apply_control_theme(h, use_dark_ctrls);
            }
        }
        for h in [
            edit_address,
            edit_filter,
            btn_overlay_primary,
            btn_overlay_secondary,
        ] {
            unsafe {
                SendMessageW(
                    h,
                    WM_SETFONT_MSG,
                    Some(WPARAM(theme.font_body.0 as usize)),
                    Some(LPARAM(0)),
                );
            }
        }
        configure_inline_edit_metrics(edit_inline, theme.font_body);
        show_hwnd(edit_address, false);
        show_hwnd(edit_inline, false);

        // Kick off navigation & background discovery immediately
        settings.nav_pane_width_dip = settings.nav_pane_width_dip.clamp(150, 460);

        if is_bench_or_test_session {
            let prop_w: Vec<u16> = format!("{PROP_IS_BENCH_OR_TEST}\0")
                .encode_utf16()
                .collect();
            unsafe {
                let _ = SetPropW(
                    hwnd,
                    PCWSTR(prop_w.as_ptr()),
                    Some(HANDLE(std::ptr::dangling_mut())),
                );
            }
        }
        let initial_channel = settings.update_channel;
        let settings_override = opts.settings_override.clone();

        let state = Rc::new(RefCell::new(WindowInner {
            hwnd,
            dpi,
            theme,
            theme_override: opts.theme_override,
            listview,
            this_pc_view,
            treeview,
            tooltip,
            tooltip_count: 0,
            edit_address,
            edit_filter,
            edit_inline,
            btn_overlay_primary,
            btn_overlay_secondary,
            chrome: ChromeLayout::default(),
            hover_target: None,
            pressed_target: None,
            focused_chrome_idx: None,
            last_focused_child: None,
            address_editing: false,
            inline_mode: None,
            pending_click_rename: None,
            in_modal_prompt: false,
            list_view_intended_visible: true,
            this_pc_intended_visible: false,
            this_pc_anchor_row: None,
            narrow_filter_swapped: false,
            drawer_open: false,
            dragging_splitter: false,
            splitter_rect: RECT::default(),
            tree_rect: RECT::default(),
            list_rect: RECT::default(),
            tabs: vec![initial_tab],
            active_tab: 0,
            next_tab_id: 2,
            inactive_cache: InactiveViewCache::new(),
            closed_tabs: VecDeque::new(),
            recent_destinations: VecDeque::new(),
            recent_ops: RecentOpHistory::default(),
            last_transfer_reveal: None,
            pending_transfer_dest: None,
            status_action_label: None,
            scroll_top_visible: false,
            tab_drag: None,
            pin_drag: None,
            drag_hover_tab_id: None,
            next_probe_gen: 0,
            pending_probes: HashMap::new(),
            link_open: None,
            reopened: HashMap::new(),
            icon_cache: IconCache::new(),
            jobs,
            ops_sta: None,
            transfer_win: None,
            quicklook: None,
            pasted_cuts: HashMap::new(),
            moved_cuts: Vec::new(),
            close_after_ops: false,
            self_clipboard_write: false,
            clipboard_listener_registered: false,
            drop_registered: false,
            tree_drop_registered: false,
            this_pc_drop_registered: false,
            main_drop_registered: false,
            defer_init_done: false,
            undo_stack: UndoStack::new(),
            no_undo_through: 0,
            folder_sizes: HashMap::new(),
            archive_passwords: HashMap::new(),
            pending_op_meta: HashMap::new(),
            watcher: None,
            watched_dir: None,
            breadcrumb_req_gen: 0,
            breadcrumb_cancel: None,
            limits: opts.limits,
            fake_mode: opts.fake_mode,
            fake_target,
            proj_pending: false,
            refresh: None,
            refresh_generation: 0,
            load_started: None,
            refresh_not_before: None,
            metrics: opts.metrics,
            settings,
            settings_saver,
            settings_override,
            dirty_settings: DirtyFields::default(),
            settings_save_posted: false,
            cut_paths: HashSet::new(),
            suppress_edit_change: false,
            bench_actions: opts.bench_actions,
            bench_cursor: 0,
            bench_exit_after_settled_ms: opts.bench_exit_after_settled_ms,
            window_active: true,
            placement_ready: false,
            everything_available: None,
            lightpad_available: None,
            lightframe_available: None,
            companion_icons: AppIconCache::default(),
            checking_update: false,
            installing_update: false,
            available_update: None,
            update_events: Arc::new(Mutex::new(VecDeque::new())),
            install_events: Arc::new(Mutex::new(VecDeque::new())),
            status_banner_notice: settings_notice,
            deferred_ui: None,
            pending_sync: PendingWinSync::default(),
            drives: Vec::new(),
            drive_space_timer_armed: false,
            shell_integrations: opts.shell_integrations && !is_bench_or_test_session,
            pending_unpin_paths: Vec::new(),
            jump_list_posted: false,
            jump_list_again: false,
            jump_list_at: None,
            eject_busy: false,
            thumb_pending: HashSet::new(),
            thumb_failed: HashSet::new(),
            column_catalog: builtin_column_descriptors(),
            column_catalog_loaded: false,
            shell_prop_pending: HashSet::new(),
        }));

        let raw_ptr = Rc::into_raw(Rc::clone(&state)) as isize;
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_ptr);
        }

        {
            let mut inner = state.borrow_mut();
            inner.layout_children();
            inner.request_missing_tree_icons();
            inner.start_navigation(0, initial_loc, opts.select_entry, None);
            for extra_loc in extra_startup_tabs {
                inner.open_tab(extra_loc, false);
            }
            inner.switch_to_tab(relaunch_active);
            if !inner.bench_actions.is_empty() {
                unsafe {
                    SetTimer(Some(hwnd), IDT_BENCH_STEP, 50, None);
                }
            }
        }
        flush_win_sync(&state);

        let show_cmd = if state.borrow().settings.placement.maximized {
            SW_MAXIMIZE
        } else {
            SW_SHOWNORMAL
        };
        unsafe {
            // Unit tests use the real window but keep it hidden, off the user's desktop.
            if !cfg!(test) {
                let _ = ShowWindow(hwnd, show_cmd);
            }
            SetTimer(Some(hwnd), IDT_DEFER_INIT, 200, None);
        }
        state.borrow_mut().placement_ready = true;
        if let Some(ref m) = state.borrow().metrics {
            m.record("window_visible", Some(1), None, None, None);
        }

        if !cfg!(test) && !is_bench_or_test_session {
            let events = Arc::clone(&state.borrow().update_events);
            let hwnd_raw = hwnd.0 as isize;
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(
                    update::INITIAL_CHECK_DELAY_MS,
                ));
                let result = update::check_for_update(initial_channel);
                if let Ok(mut q) = events.lock() {
                    q.push_back(UpdateCheckEvent {
                        manual: false,
                        channel: initial_channel,
                        result,
                    });
                }
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut _)),
                        WM_APP_UPDATE_RESULT,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            });
        }

        Ok(Self { hwnd, state })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn handle_global_keydown(&self, vk: u16, lparam: LPARAM, focus: HWND) -> bool {
        self.state.borrow_mut().cancel_pending_click_rename();
        let ctrl = is_key_down(VK_CONTROL.0 as i32);
        let alt = is_key_down(VK_MENU.0 as i32);
        let shift = is_key_down(VK_SHIFT.0 as i32);
        let is_edit = {
            let s = self.state.borrow();
            focus == s.edit_address || focus == s.edit_filter || focus == s.edit_inline
        };

        // Tab & window shortcuts
        if ctrl && shift && !alt && vk == b'F' as u16 {
            self.dispatch_command(Command::OpenInEverything);
            return true;
        }
        if ctrl && shift && !alt && vk == b'N' as u16 && !is_edit {
            self.dispatch_command(Command::NewFolder);
            return true;
        }
        if ctrl && shift && !alt && vk == b'C' as u16 && !is_edit {
            self.dispatch_command(Command::CopyAsPath);
            return true;
        }
        if ctrl && shift && !alt && vk == b'M' as u16 && !is_edit {
            self.dispatch_command(Command::MoveSelectedTo);
            return true;
        }
        if ctrl && !shift && !alt && vk == b'K' as u16 {
            self.dispatch_command(Command::OpenFolderPicker);
            return true;
        }
        if (ctrl && shift && !alt && vk == b'P' as u16)
            || (!ctrl && !shift && !alt && vk == VK_F1.0)
        {
            self.dispatch_command(Command::OpenCommandPalette);
            return true;
        }
        if ctrl && shift && !alt && vk == b'T' as u16 {
            self.dispatch_command(Command::ReopenClosedTab);
            return true;
        }
        if ctrl && !shift && !alt && vk == b'T' as u16 {
            self.dispatch_command(Command::NewTab);
            return true;
        }
        if ctrl && shift && !alt && vk == b'D' as u16 {
            self.dispatch_command(Command::DuplicateTab);
            return true;
        }
        if ctrl && !shift && !alt && vk == b'D' as u16 && !is_edit {
            self.dispatch_command(Command::QuickDuplicate);
            return true;
        }
        if ctrl && !shift && !alt && vk == b'H' as u16 && !is_edit {
            self.dispatch_command(Command::ToggleHidden);
            return true;
        }
        if ctrl && !shift && !alt && vk == b'Z' as u16 && !is_edit {
            self.dispatch_command(Command::Undo);
            return true;
        }
        if ctrl && !shift && !alt && vk == b'Y' as u16 && !is_edit {
            self.dispatch_command(Command::Redo);
            return true;
        }
        if ctrl && shift && !alt && vk == b'I' as u16 && !is_edit {
            self.dispatch_command(Command::InvertSelection);
            return true;
        }
        if ctrl && !shift && !alt && vk == b'N' as u16 {
            self.dispatch_command(Command::NewWindow);
            return true;
        }
        if ctrl && !shift && !alt && vk == b'W' as u16 {
            self.dispatch_command(Command::CloseTab);
            return true;
        }
        if ctrl && (vk == VK_TAB.0 || vk == VK_PRIOR.0 || vk == VK_NEXT.0) {
            let prev = if vk == VK_PRIOR.0 {
                true
            } else if vk == VK_NEXT.0 {
                false
            } else {
                shift
            };
            self.dispatch_command(if prev {
                Command::PrevTab
            } else {
                Command::NextTab
            });
            return true;
        }
        if ctrl && shift && !alt && (b'1' as u16..=b'4' as u16).contains(&vk) && !is_edit {
            let mode = match vk - b'1' as u16 {
                0 => FolderViewMode::Detailed,
                1 => FolderViewMode::List,
                2 => FolderViewMode::SmallIcons,
                _ => FolderViewMode::Thumbnails,
            };
            self.dispatch_command(Command::SetFolderView(mode));
            return true;
        }
        if ctrl && !shift && !alt && (b'1' as u16..=b'8' as u16).contains(&vk) {
            self.dispatch_command(Command::SelectTabIndex((vk - b'1' as u16) as usize));
            return true;
        }
        if ctrl && !shift && !alt && vk == b'9' as u16 {
            self.dispatch_command(Command::SelectLastTab);
            return true;
        }
        if (ctrl && !shift && !alt && vk == b'L' as u16)
            || (alt && !ctrl && !shift && vk == b'D' as u16)
        {
            self.dispatch_command(Command::FocusAddress);
            return true;
        }
        if (ctrl && !shift && !alt && (vk == b'F' as u16 || vk == b'E' as u16)) || vk == VK_F3.0 {
            self.dispatch_command(Command::FocusFilter);
            return true;
        }
        if alt && vk == b'N' as u16 {
            self.dispatch_command(Command::ToggleDrawerOrTree);
            return true;
        }
        if alt && vk == b'M' as u16 {
            self.dispatch_command(Command::OpenMoreMenu);
            return true;
        }
        if alt && !ctrl && !shift && vk == b'S' as u16 {
            self.dispatch_command(Command::ToggleSearchSubfolders);
            return true;
        }
        if alt && !ctrl && !shift && vk == b'R' as u16 {
            self.dispatch_command(Command::ToggleSearchRegex);
            return true;
        }
        if vk == VK_F5.0 {
            self.dispatch_command(Command::Refresh);
            return true;
        }
        if vk == VK_F6.0 {
            self.dispatch_command(Command::CycleRegion(!shift));
            return true;
        }
        if alt && vk == VK_LEFT.0 {
            self.dispatch_command(Command::Back);
            return true;
        }
        if alt && vk == VK_RIGHT.0 {
            self.dispatch_command(Command::Forward);
            return true;
        }
        if alt && vk == VK_UP.0 {
            self.dispatch_command(Command::Up);
            return true;
        }
        if alt && shift && !ctrl && vk == VK_RETURN.0 && !is_edit {
            self.dispatch_command(Command::ComputeFolderSizes);
            return true;
        }
        if alt && !shift && !ctrl && vk == VK_RETURN.0 && !is_edit {
            self.dispatch_command(Command::Properties);
            return true;
        }
        if ((shift && vk == VK_F10.0) || (!ctrl && !alt && !shift && vk == VK_APPS.0)) && !is_edit {
            self.show_context_menu_for_focus(focus);
            return true;
        }

        // Inside text edits: edit owns Delete, Ctrl+A/C/X/V/Z, etc.
        if is_edit {
            if vk == VK_F2.0 && !ctrl && !alt && !shift && focus == self.state.borrow().edit_inline
            {
                self.cycle_inline_rename_selection();
                return true;
            }
            if alt && vk == VK_DOWN.0 && focus == self.state.borrow().edit_filter {
                self.dispatch_command(Command::OpenFilterMenu);
                return true;
            }
            if vk == VK_TAB.0 && !ctrl && !alt && focus == self.state.borrow().edit_inline {
                self.commit_inline_rename_and_advance(!shift);
                return true;
            }
            if vk == VK_RETURN.0 {
                let (addr_h, inline_h) = {
                    let s = self.state.borrow();
                    (s.edit_address, s.edit_inline)
                };
                if focus == addr_h {
                    self.commit_address_bar();
                } else if focus == inline_h {
                    self.commit_inline_edit();
                } else {
                    self.focus_list_from_filter();
                }
                return true;
            }
            if vk == VK_ESCAPE.0 {
                let (addr_h, inline_h) = {
                    let s = self.state.borrow();
                    (s.edit_address, s.edit_inline)
                };
                if focus == addr_h {
                    self.cancel_address_edit();
                } else if focus == inline_h {
                    self.cancel_inline_edit();
                } else {
                    self.dispatch_command(Command::ClearFilter);
                }
                return true;
            }
            return false;
        }

        // Chrome toolbar / keyboard focus handling when focus is on main window
        if focus == self.hwnd && self.handle_chrome_focus_key(vk) {
            return true;
        }

        // TreeView Enter / splitter keyboard resize
        if focus == self.state.borrow().treeview.hwnd {
            if ctrl && shift && vk == VK_LEFT.0 {
                self.adjust_tree_width(-24);
                return true;
            }
            if ctrl && shift && vk == VK_RIGHT.0 {
                self.adjust_tree_width(24);
                return true;
            }
        }

        if vk == VK_BACK.0 {
            self.dispatch_command(Command::Back);
            return true;
        }
        if vk == VK_ESCAPE.0 {
            let mut handled = false;
            let mut release_capture = false;
            {
                let mut inner = self.state.borrow_mut();
                if inner.pin_drag.take().is_some() {
                    inner.treeview.clear_insert_mark();
                    handled = true;
                    release_capture = true;
                } else if inner.drawer_open {
                    inner.drawer_open = false;
                    inner.layout_children();
                    handled = true;
                } else if inner.narrow_filter_swapped {
                    inner.narrow_filter_swapped = false;
                    inner.execute_command(Command::ClearFilter);
                    handled = true;
                }
            }
            if release_capture {
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            if handled {
                return true;
            }
            let has_pending = {
                let s = self.state.borrow();
                let tid = s.active_tab().tab_id;
                s.active_tab().pending.is_some()
                    || s.pending_probes.contains_key(&tid)
                    || s.refresh.as_ref().is_some_and(|r| r.by_user)
            };
            if has_pending {
                self.dispatch_command(Command::CancelPending);
                return true;
            }
            let has_filter = !self.state.borrow().active_tab().saved_filter.is_empty();
            if has_filter {
                self.dispatch_command(Command::ClearFilter);
                return true;
            }
            let cleared_cut = {
                let mut inner = self.state.borrow_mut();
                if !inner.cut_paths.is_empty() {
                    inner.cut_paths.clear();
                    inner.pending_sync.repaint_lv = true;
                    true
                } else {
                    false
                }
            };
            if cleared_cut {
                flush_win_sync(&self.state);
                return true;
            }
        }

        // File-level shortcuts when ListView or ThisPcView has focus
        let (
            lv_hwnd,
            this_pc_hwnd,
            main_hwnd,
            edit_addr,
            edit_filt,
            edit_inline,
            lv_visible,
            this_pc_visible,
        ) = {
            let s = self.state.borrow();
            (
                s.listview.hwnd,
                s.this_pc_view.hwnd,
                s.hwnd,
                s.edit_address,
                s.edit_filter,
                s.edit_inline,
                s.list_view_intended_visible,
                s.this_pc_intended_visible,
            )
        };
        if focus == lv_hwnd || focus == this_pc_hwnd {
            if focus == lv_hwnd && !ctrl && !alt && !shift && vk == VK_OEM_2.0 {
                self.dispatch_command(Command::FocusFilter);
                return true;
            }
            if focus == lv_hwnd && !ctrl && !alt && !shift && vk == VK_ADD.0 {
                self.dispatch_command(Command::SelectByPattern);
                return true;
            }
            if vk == VK_SPACE.0 && !ctrl && !alt && !shift {
                if focus == lv_hwnd {
                    self.dispatch_command(Command::ToggleQuickLook);
                    return true;
                }
                return false;
            }
            if vk == VK_RETURN.0 {
                self.dispatch_command(Command::OpenFocused);
                return true;
            }
            if vk == VK_F2.0 {
                self.dispatch_command(Command::Rename);
                return true;
            }
            if vk == VK_DELETE.0 {
                if is_permanent_delete_key(vk, lparam, shift, is_key_toggled(VK_NUMLOCK.0 as i32)) {
                    self.dispatch_command(Command::DeletePermanent);
                } else {
                    self.dispatch_command(Command::DeleteRecycle);
                }
                return true;
            }
            if ctrl && vk == b'A' as u16 {
                self.state.borrow_mut().select_all_visible();
                flush_win_sync(&self.state);
                return true;
            }
            if ctrl && vk == b'C' as u16 {
                self.dispatch_command(Command::Copy);
                return true;
            }
            if ctrl && vk == b'X' as u16 {
                self.dispatch_command(Command::Cut);
                return true;
            }
            if ctrl && vk == b'V' as u16 {
                self.dispatch_command(Command::Paste);
                return true;
            }
        } else if ctrl && !alt && !shift && vk == b'V' as u16 {
            let focus_is_edit = focus == edit_addr || focus == edit_filt || focus == edit_inline;
            let focus_is_main_or_null = focus == main_hwnd || focus.0.is_null();
            if should_route_empty_folder_paste(
                focus_is_main_or_null,
                focus_is_edit,
                lv_visible,
                this_pc_visible,
            ) {
                self.dispatch_command(Command::Paste);
                return true;
            }
        }

        false
    }

    fn handle_chrome_focus_key(&self, vk: u16) -> bool {
        let mut inner = self.state.borrow_mut();
        let len = inner.chrome.buttons.len();
        if len == 0 {
            return false;
        }
        let next_idx = if vk == VK_RIGHT.0 || vk == VK_DOWN.0 {
            next_enabled_chrome_index(&inner.chrome.buttons, inner.focused_chrome_idx, 1)
        } else if vk == VK_LEFT.0 || vk == VK_UP.0 {
            next_enabled_chrome_index(&inner.chrome.buttons, inner.focused_chrome_idx, -1)
        } else if vk == VK_HOME.0 {
            next_enabled_chrome_index(&inner.chrome.buttons, None, 0)
        } else if vk == VK_END.0 {
            inner
                .chrome
                .buttons
                .iter()
                .rposition(|b| b.enabled)
                .or(Some(len - 1))
        } else {
            None
        };
        if let Some(idx) = next_idx {
            let moved = inner.focused_chrome_idx != Some(idx);
            inner.focused_chrome_idx = Some(idx);
            inner.hover_target = Some(inner.chrome.buttons[idx].target.clone());
            unsafe {
                let _ = InvalidateRect(Some(inner.hwnd), None, false);
            }
            drop(inner);
            if moved {
                announce_focused_chrome_button(&self.state);
            }
            return true;
        }
        if (vk == VK_RETURN.0 || vk == VK_SPACE.0)
            && let Some(idx) = inner.focused_chrome_idx
            && let Some(btn) = inner.chrome.buttons.get(idx).cloned()
            && btn.enabled
        {
            inner.activate_chrome_target(&btn.target);
            drop(inner);
            flush_win_sync(&self.state);
            drain_deferred_ui(&self.state);
            flush_win_sync(&self.state);
            return true;
        }
        false
    }

    pub fn note_listview_lbutton_down(&self, msg_hwnd: HWND, lparam: LPARAM) {
        let mut inner = self.state.borrow_mut();
        inner.cancel_pending_click_rename();
        if msg_hwnd != inner.listview.hwnd {
            return;
        }
        let x = (lparam.0 & 0xFFFF) as i16 as i32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
        if inner.listview.eject_root_at_point(x, y).is_some() {
            return;
        }
        let focus_in_list = unsafe { GetFocus() } == inner.listview.hwnd;
        let modifiers_down = is_key_down(VK_CONTROL.0 as i32)
            || is_key_down(VK_SHIFT.0 as i32)
            || is_key_down(VK_MENU.0 as i32);
        let elig = inner.active_eligibility(has_clipboard_files());
        let mut ht = LVHITTESTINFO {
            pt: POINT { x, y },
            ..Default::default()
        };
        let hit_msg = if inner.settings.view_mode == FolderViewMode::Detailed {
            LVM_SUBITEMHITTEST
        } else {
            LVM_HITTEST
        };
        let hit_row = unsafe {
            SendMessageW(
                inner.listview.hwnd,
                hit_msg,
                None,
                Some(LPARAM(&mut ht as *mut _ as isize)),
            )
            .0
        };
        let is_on_label = hit_row >= 0
            && (ht.flags & LVHT_ONITEMLABEL).0 != 0
            && (inner.settings.view_mode != FolderViewMode::Detailed || ht.iSubItem == 0);
        let (is_fs_path, sel_count, down_item, sole_matches) =
            if let Some(ref view) = inner.active_tab().committed {
                let fs = matches!(view.location, Location::FsPath(_));
                let sc = view.selected_keys.len();
                let item = if hit_row >= 0 {
                    view.entry_index_at_row(hit_row as usize).map(|ei| {
                        let key = view.snapshot.entry_key(ei);
                        let matched = view.selected_keys.contains(&key);
                        ((hit_row as usize, key, is_on_label), matched)
                    })
                } else {
                    None
                };
                match item {
                    Some((d, m)) => (fs, sc, Some(d), m),
                    None => (fs, sc, None, false),
                }
            } else {
                (false, 0, None, false)
            };

        if let Some((row, key)) = evaluate_click_rename_arm(
            down_item,
            sel_count,
            sole_matches,
            elig.can_rename,
            is_fs_path,
            focus_in_list,
            inner.inline_mode.is_some(),
            inner.in_modal_prompt,
            modifiers_down,
        ) {
            inner.pending_click_rename = Some(PendingClickRename {
                row,
                key,
                down_pt: POINT { x, y },
                armed: false,
            });
        }
    }

    pub fn note_listview_lbutton_dblclk(&self, msg_hwnd: HWND) {
        let lv = self.state.borrow().listview.hwnd;
        if msg_hwnd == lv {
            self.state.borrow_mut().cancel_pending_click_rename();
        }
    }

    pub fn handle_xbutton(&self, xbutton: u16) -> bool {
        let Some(cmd) = command_for_xbutton(xbutton) else {
            return false;
        };
        self.dispatch_command(cmd);
        true
    }

    /// Keys for the windows beside the main one that are open while it stays usable.
    pub fn handle_side_window_keydown(&self, root: HWND, msg_hwnd: HWND, vk: u16) -> bool {
        let inner = self.state.borrow();
        if let Some(ref tw) = inner.transfer_win
            && tw.hwnd() == root
        {
            return tw.handle_keydown(msg_hwnd, vk);
        }
        if let Some(ref ql) = inner.quicklook
            && ql.hwnd() == root
        {
            return ql.handle_keydown(msg_hwnd, vk);
        }
        false
    }

    fn adjust_tree_width(&self, delta_dip: i32) {
        {
            let mut inner = self.state.borrow_mut();
            inner.settings.nav_pane_width_dip =
                (inner.settings.nav_pane_width_dip + delta_dip).clamp(150, 460);
            inner.dirty_settings.nav_pane_width_dip = true;
            inner.request_settings_save();
            inner.layout_children();
        }
        flush_win_sync(&self.state);
    }

    fn cycle_inline_rename_selection(&self) {
        let mut inner = self.state.borrow_mut();
        let edit_hwnd = inner.edit_inline;
        let current_text = get_window_text_string(edit_hwnd);
        let Some(InlineEditMode::Rename {
            is_dir,
            ref mut sel_cycle,
            ..
        }) = inner.inline_mode
        else {
            return;
        };
        let full_len = current_text.encode_utf16().count();
        let (stem_start, stem_end) = rename_stem_selection(&current_text, is_dir);
        let has_ext = !is_dir && stem_end < full_len;
        *sel_cycle = (*sel_cycle + 1) % if has_ext { 3 } else { 2 };
        let (start, end) = match *sel_cycle {
            0 => (stem_start, stem_end),
            1 => (0, full_len),
            _ => ((stem_end + 1).min(full_len), full_len),
        };
        unsafe {
            let _ = SendMessageW(
                edit_hwnd,
                EM_SETSEL_MSG,
                Some(WPARAM(start)),
                Some(LPARAM(end as isize)),
            );
        }
    }

    fn show_context_menu_for_focus(&self, focus: HWND) {
        let (tv_hwnd, lv_hwnd, this_pc_hwnd) = {
            let s = self.state.borrow();
            (s.treeview.hwnd, s.listview.hwnd, s.this_pc_view.hwnd)
        };
        if focus == tv_hwnd {
            let focused_info = self.state.borrow().treeview.focused_item_screen_rect();
            if let Some((hitem, rc)) = focused_info {
                let pt = POINT {
                    x: (rc.left + rc.right) / 2,
                    y: rc.bottom,
                };
                self.state
                    .borrow_mut()
                    .prepare_tree_context_menu_for_hitem(hitem.0, pt);
                drain_deferred_ui(&self.state);
                flush_win_sync(&self.state);
                return;
            }
            let mut pt = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
            }
            self.state.borrow_mut().prepare_tree_context_menu(pt);
            drain_deferred_ui(&self.state);
            flush_win_sync(&self.state);
        } else if focus == lv_hwnd || focus == this_pc_hwnd || focus == self.hwnd {
            let pt = self.keyboard_context_menu_point(focus);
            self.state.borrow_mut().prepare_list_context_menu(pt);
            drain_deferred_ui(&self.state);
            flush_win_sync(&self.state);
        }
    }

    fn keyboard_context_menu_point(&self, focus: HWND) -> POINT {
        let inner = self.state.borrow();
        if focus == inner.listview.hwnd
            && let Some(row) = inner.listview.focused_row()
            && let Some(rc) = inner.listview.label_rect(row)
        {
            let mut pt = POINT {
                x: rc.left + (rc.right - rc.left).min(inner.dpi.scale(120)) / 2,
                y: rc.bottom,
            };
            unsafe {
                let _ = ClientToScreen(inner.listview.hwnd, &mut pt);
            }
            return pt;
        }
        let target_hwnd = if focus == inner.this_pc_view.hwnd {
            inner.this_pc_view.hwnd
        } else if focus == inner.listview.hwnd {
            inner.listview.hwnd
        } else {
            inner.hwnd
        };
        let mut rc = RECT::default();
        if unsafe { GetWindowRect(target_hwnd, &mut rc) }.is_ok() {
            return POINT {
                x: rc.left + (rc.right - rc.left) / 4,
                y: rc.top + (rc.bottom - rc.top) / 4,
            };
        }
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        pt
    }

    pub fn dispatch_command(&self, cmd: Command) {
        self.state.borrow_mut().execute_command(cmd);
        flush_win_sync(&self.state);
        drain_deferred_ui(&self.state);
        flush_win_sync(&self.state);
    }

    fn commit_inline_edit(&self) {
        self.state.borrow_mut().commit_inline_edit_inner();
        flush_win_sync(&self.state);
        drain_deferred_ui(&self.state);
        flush_win_sync(&self.state);
    }

    fn commit_inline_rename_and_advance(&self, forward: bool) {
        self.state
            .borrow_mut()
            .commit_inline_rename_and_advance_inner(forward);
        flush_win_sync(&self.state);
        drain_deferred_ui(&self.state);
        flush_win_sync(&self.state);
    }

    fn cancel_inline_edit(&self) {
        {
            let mut inner = self.state.borrow_mut();
            inner.inline_mode = None;
            inner.pending_sync.inline_hide = true;
            inner.pending_sync.focus_target = Some(inner.active_list_hwnd());
            let idx = inner.active_tab;
            if inner.tabs[idx].needs_reconcile {
                inner.tabs[idx].needs_reconcile = false;
                inner.start_in_place_refresh(idx, true);
            }
        }
        flush_win_sync(&self.state);
    }

    fn commit_address_bar(&self) {
        let (raw, committed_loc) = {
            let inner = self.state.borrow();
            let txt = get_window_text_string(inner.edit_address);
            let base = inner
                .active_tab()
                .committed
                .as_ref()
                .map(|c| c.location.clone());
            (txt, base)
        };
        match parse_address_input(&raw, committed_loc.as_ref()) {
            Ok(Location::ThisPc) => {
                let mut inner = self.state.borrow_mut();
                inner.set_address_editing(false);
                let active = inner.active_tab;
                inner.start_navigation(active, Location::ThisPc, None, None);
            }
            Ok(Location::RecycleBin) => {
                let mut inner = self.state.borrow_mut();
                inner.set_address_editing(false);
                let active = inner.active_tab;
                inner.start_navigation(active, Location::RecycleBin, None, None);
            }
            Ok(Location::Archive { archive, inner }) => {
                let mut loc_inner = self.state.borrow_mut();
                loc_inner.set_address_editing(false);
                let active = loc_inner.active_tab;
                loc_inner.start_navigation(
                    active,
                    Location::Archive { archive, inner },
                    None,
                    None,
                );
            }
            Ok(Location::FsPath(wp)) => {
                let mut inner = self.state.borrow_mut();
                inner.set_address_editing(false);
                let active = inner.active_tab;
                let tab_id = inner.tabs[active].tab_id;
                let probe_gen = inner.begin_tab_probe(tab_id);
                inner.jobs.request_address_probe(tab_id, probe_gen, wp);
            }
            Err(err) => {
                let mut inner = self.state.borrow_mut();
                let idx = inner.active_tab;
                let target = inner.tabs[idx].visible_location().clone();
                inner.tabs[idx].error = Some(NavError {
                    target,
                    title: "Invalid path".to_string(),
                    detail: err.user_message().to_string(),
                    can_go_back: inner.tabs[idx].committed.is_some(),
                    after_partial: false,
                });
                inner.refresh_chrome_and_overlays();
            }
        }
        flush_win_sync(&self.state);
    }

    fn cancel_address_edit(&self) {
        {
            let mut inner = self.state.borrow_mut();
            let tab_id = inner.active_tab().tab_id;
            inner.cancel_tab_address_probe(tab_id);
            inner.set_address_editing(false);
            inner.pending_sync.focus_target = Some(inner.active_list_hwnd());
        }
        flush_win_sync(&self.state);
    }

    fn focus_list_from_filter(&self) {
        let (hwnd, edit_filter, lv) = {
            let s = self.state.borrow();
            (s.hwnd, s.edit_filter, s.active_list_hwnd())
        };
        unsafe {
            let _ = KillTimer(Some(hwnd), IDT_FILTER_DEBOUNCE);
        }
        let text = get_window_text_string(edit_filter);
        let needs_apply = {
            let s = self.state.borrow();
            s.active_tab().saved_filter != text
        };
        if needs_apply {
            self.state.borrow_mut().apply_filter_text(text);
            flush_win_sync(&self.state);
        }
        unsafe {
            let _ = SetFocus(Some(lv));
        }
    }

    pub fn shutdown(&self) {
        let (jobs, ops_sta) = {
            let mut inner = self.state.borrow_mut();
            inner.watcher.take();
            inner.settings_save_posted = false;
            inner.capture_window_placement();
            (Rc::clone(&inner.jobs), inner.ops_sta.clone())
        };
        flush_settings_outside(&self.state, SETTINGS_FLUSH_TIMEOUT);
        jobs.shutdown();
        if let Some(ops) = ops_sta {
            ops.shutdown();
        }
    }
}

impl WindowInner {
    fn ops_is_busy(&self) -> bool {
        self.ops_sta.as_ref().is_some_and(|o| o.is_busy())
    }

    fn in_flight_ops(&self) -> InFlightOpsSnapshot {
        self.ops_sta
            .as_ref()
            .map(|o| o.in_flight_snapshot())
            .unwrap_or_default()
    }

    fn active_eligibility(&self, has_clip: bool) -> CommandEligibility {
        let in_flight = self.in_flight_ops();
        CommandEligibility::compute_with_in_flight(self.active_tab(), has_clip, &in_flight)
    }

    fn ensure_ops_sta(&mut self) -> Arc<OpsStaHost> {
        if let Some(ref existing) = self.ops_sta {
            return Arc::clone(existing);
        }
        let started = OpsStaHost::start();
        self.ops_sta = Some(Arc::clone(&started));
        started
    }

    fn tab_strings(&self) -> Vec<String> {
        self.tabs
            .iter()
            .map(|t| t.visible_location().edit_string())
            .collect()
    }

    fn active_tab(&self) -> &TabState {
        &self.tabs[self.active_tab]
    }

    fn active_tab_mut(&mut self) -> &mut TabState {
        let idx = self.active_tab;
        &mut self.tabs[idx]
    }

    fn is_everything_available(&mut self) -> bool {
        if let Some(cached) = self.everything_available {
            return cached;
        }
        let avail = resolve_everything_exe(
            self.settings.everything_mode,
            &self.settings.everything_custom_path,
        )
        .is_some();
        self.everything_available = Some(avail);
        avail
    }

    fn is_companion_available(&mut self, app: CompanionApp) -> bool {
        let cached = match app {
            CompanionApp::LightPad => self.lightpad_available,
            CompanionApp::LightFrame => self.lightframe_available,
        };
        if let Some(v) = cached {
            return v;
        }
        let avail = match app {
            CompanionApp::LightPad => resolve_companion_exe(
                CompanionApp::LightPad,
                self.settings.lightpad_mode,
                &self.settings.lightpad_custom_path,
            )
            .is_some(),
            CompanionApp::LightFrame => resolve_companion_exe(
                CompanionApp::LightFrame,
                self.settings.lightframe_mode,
                &self.settings.lightframe_custom_path,
            )
            .is_some(),
        };
        match app {
            CompanionApp::LightPad => self.lightpad_available = Some(avail),
            CompanionApp::LightFrame => self.lightframe_available = Some(avail),
        }
        avail
    }

    fn companion_icon(&mut self, app: CompanionApp) -> Option<isize> {
        if !self.is_companion_available(app) {
            return None;
        }
        let (slot, mode, custom) = match app {
            CompanionApp::LightPad => (
                AppIconSlot::LightPad,
                self.settings.lightpad_mode,
                &self.settings.lightpad_custom_path,
            ),
            CompanionApp::LightFrame => (
                AppIconSlot::LightFrame,
                self.settings.lightframe_mode,
                &self.settings.lightframe_custom_path,
            ),
        };
        let exe = resolve_companion_exe(app, mode, custom);
        let dpi = self.dpi.dpi;
        self.companion_icons.icon_for(slot, exe.as_deref(), dpi)
    }

    fn everything_icon(&mut self) -> Option<isize> {
        if !self.is_everything_available() {
            return None;
        }
        let exe = resolve_everything_exe(
            self.settings.everything_mode,
            &self.settings.everything_custom_path,
        );
        let dpi = self.dpi.dpi;
        self.companion_icons
            .icon_for(AppIconSlot::Everything, exe.as_deref(), dpi)
    }

    fn current_update_pill_label(&self) -> Option<String> {
        if self.installing_update {
            Some("Updating…".to_string())
        } else {
            self.available_update
                .as_ref()
                .map(|info| format!("Update v{}", info.version))
        }
    }

    fn set_address_editing(&mut self, editing: bool) {
        self.address_editing = editing;
        if editing {
            self.narrow_filter_swapped = false;
            self.pending_sync.address_edit_text =
                Some(self.active_tab().visible_location().edit_string());
            self.layout_children();
            self.pending_sync.focus_target = Some(self.edit_address);
        } else {
            self.layout_children();
        }
        self.pending_sync.repaint_main = true;
    }

    fn compute_chrome_and_tips(&mut self, w: i32, h: i32) {
        let d = self.dpi;
        let can_ev = self.is_everything_available();
        let elig = self.active_eligibility(has_clipboard_files());
        let filter_txt = self.active_tab().saved_filter.clone();
        let search_subfolders = self.active_tab().search_subfolders;
        let search_regex = self.active_tab().search_regex;
        let filter_error = self.active_tab().search_error.is_some();
        let update_label = self.current_update_pill_label();

        self.chrome = ChromeLayout::compute(
            w,
            h,
            &d,
            &self.tabs,
            self.active_tab,
            &elig,
            self.address_editing,
            self.narrow_filter_swapped,
            &filter_txt,
            search_subfolders,
            search_regex,
            filter_error,
            can_ev,
            update_label.as_deref(),
            self.settings.view_mode,
        );
        let action_label = self.status_action_label.clone();
        self.scroll_top_visible = self.should_show_scroll_top();
        self.chrome.set_scroll_top(w, &d, self.scroll_top_visible);
        self.chrome
            .set_status_action(w, &d, action_label.as_deref());
        if let Some(drag) = self.tab_drag
            && drag.dragging
        {
            let ind_x = self.chrome.tab_drop_indicator_x(drag.drop_idx);
            self.chrome.set_drag_indicator(ind_x);
        }
    }

    /// Highlight what the mouse is over, and repaint only the bars that this changes.
    fn set_hover_target(&mut self, target: Option<ChromeTarget>) {
        let old = std::mem::replace(&mut self.hover_target, target);
        for target in [&old, &self.hover_target].into_iter().flatten() {
            if target.is_in_status_bar() {
                self.pending_sync.repaint_status_bar = true;
            } else {
                self.pending_sync.repaint_top_bars = true;
            }
        }
    }

    fn refresh_chrome_only(&mut self) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        let w = (rc.right - rc.left).max(200);
        let h = (rc.bottom - rc.top).max(200);
        self.compute_chrome_and_tips(w, h);
        self.pending_sync.repaint_main = true;
    }

    fn layout_children(&mut self) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        let w = (rc.right - rc.left).max(200);
        let h = (rc.bottom - rc.top).max(200);
        let d = self.dpi;

        self.compute_chrome_and_tips(w, h);

        let tab_ref = self.active_tab();
        let filter_cue = filter_cue_for_location(
            tab_ref.visible_location(),
            tab_ref.search_subfolders,
            tab_ref.search_regex,
        );
        let is_recycle_bin = matches!(tab_ref.visible_location(), Location::RecycleBin);
        let show_folder_col = tab_ref.is_showing_search_results() || is_recycle_bin;
        let active_sort = tab_ref
            .committed
            .as_ref()
            .map(|c| c.sort)
            .unwrap_or(self.settings.default_sort);
        self.sync_active_details_columns(show_folder_col, is_recycle_bin, active_sort, false);
        self.listview.sync_column_headers(is_recycle_bin);
        let addr_rect = if self.address_editing
            && self.chrome.address_edit_rect.right > self.chrome.address_edit_rect.left
        {
            Some(self.chrome.address_edit_rect)
        } else {
            None
        };
        let filter_rect = if self.chrome.filter_edit_rect.right > self.chrome.filter_edit_rect.left
        {
            Some(self.chrome.filter_edit_rect)
        } else {
            None
        };

        let top = self.chrome.content_top;
        let bot = self.chrome.status_top - 1;
        let narrow = self.chrome.narrow_mode;
        if !narrow && self.drawer_open {
            self.drawer_open = false;
        }

        let tree_w = d
            .scale(self.settings.nav_pane_width_dip)
            .clamp(d.min_tree_w, w / 2);
        let show_persistent_tree = !narrow && self.settings.nav_pane_visible;

        let tree_rect = if narrow && self.drawer_open {
            let drawer_w = tree_w.min(w - d.scale(48));
            let tr = RECT {
                left: 0,
                top,
                right: drawer_w,
                bottom: bot,
            };
            self.tree_rect = tr;
            self.splitter_rect = RECT {
                left: drawer_w,
                top,
                right: drawer_w + 1,
                bottom: bot,
            };
            self.list_rect = RECT {
                left: drawer_w + 1,
                top,
                right: w,
                bottom: bot,
            };
            Some(tr)
        } else if show_persistent_tree {
            let tr = RECT {
                left: 0,
                top,
                right: tree_w,
                bottom: bot,
            };
            self.tree_rect = tr;
            self.splitter_rect = RECT {
                left: tree_w,
                top,
                right: tree_w + d.splitter_w,
                bottom: bot,
            };
            let list_x = tree_w + d.splitter_w;
            self.list_rect = RECT {
                left: list_x,
                top,
                right: w,
                bottom: bot,
            };
            Some(tr)
        } else {
            self.tree_rect = RECT::default();
            self.splitter_rect = RECT::default();
            self.list_rect = RECT {
                left: 0,
                top,
                right: w,
                bottom: bot,
            };
            None
        };

        let list_w = (self.list_rect.right - self.list_rect.left).max(120);
        let saved_legacy = if self.settings.col_widths_dip == Settings::default().col_widths_dip {
            None
        } else {
            Some(self.settings.col_widths_dip)
        };
        let col_widths = self.listview.compute_column_layout_dynamic(
            list_w,
            d.dip_width(list_w),
            d.dpi,
            &self.settings.column_widths_dip,
            saved_legacy,
        );

        let ob_x = self.list_rect.left + d.scale(24);
        let ob_y = top + d.scale(92);
        let ob_w = d.scale(136);
        let ob_h = d.scale(33).max(d.btn_h);

        let mut buttons_for_tips: Vec<(RECT, &'static str)> = self
            .chrome
            .buttons
            .iter()
            .map(|b| (b.rect, b.tooltip))
            .collect();
        if let Some(r) = self.chrome.filter_subfolders_rect {
            buttons_for_tips.push((r, "Include subfolders (Alt+S)"));
        }
        if let Some(r) = self.chrome.filter_regex_rect {
            buttons_for_tips.push((r, "Use regular expressions (Alt+R)"));
        }
        if let Some(r) = self.chrome.filter_clear_rect {
            buttons_for_tips.push((r, "Clear filter (Esc)"));
        }
        if let Some(r) = self.chrome.filter_menu_rect {
            buttons_for_tips.push((r, "Search options (Alt+Down)"));
        }
        if let Some(r) = self.chrome.scroll_top_rect {
            buttons_for_tips.push((r, "Scroll to top (Home)"));
        }
        if let Some(r) = self.chrome.status_view_details_rect {
            buttons_for_tips.push((r, "Details view"));
        }
        if let Some(r) = self.chrome.status_view_thumbs_rect {
            buttons_for_tips.push((r, "Thumbnails view"));
        }

        self.pending_sync.layout = Some(PendingChildLayout {
            col_widths,
            lv_rect: self.list_rect,
            tree_rect,
            addr_rect,
            filter_rect,
            overlay_primary_rect: RECT {
                left: ob_x,
                top: ob_y,
                right: ob_x + ob_w,
                bottom: ob_y + ob_h,
            },
            overlay_secondary_rect: RECT {
                left: ob_x + ob_w + d.scale(12),
                top: ob_y,
                right: ob_x + ob_w * 2 + d.scale(12),
                bottom: ob_y + ob_h,
            },
            filter_cue,
            buttons_for_tips,
        });
        self.pending_sync.repaint_main = true;
    }

    fn cancel_tab_address_probe(&mut self, tab_id: u64) {
        self.pending_probes.remove(&tab_id);
        self.jobs.cancel_address_probe(tab_id);
        self.pending_sync.repaint_main = true;
    }

    fn begin_tab_probe(&mut self, tab_id: u64) -> u64 {
        self.next_probe_gen = self.next_probe_gen.saturating_add(1);
        self.pending_probes.insert(tab_id, self.next_probe_gen);
        self.next_probe_gen
    }

    /// False if the tab has been closed or has gone elsewhere since the lookup was started.
    fn end_tab_probe(&mut self, tab_id: u64, probe_gen: u64) -> bool {
        let current = self.pending_probes.get(&tab_id) == Some(&probe_gen);
        if current {
            self.pending_probes.remove(&tab_id);
        }
        current
    }

    fn open_shortcut(&mut self, link: WidePath, how: LinkOpenIn) {
        let tab_id = self.active_tab().tab_id;
        let probe_gen = self.begin_tab_probe(tab_id);
        self.link_open = Some(PendingLinkOpen {
            probe_gen,
            link: link.clone(),
            how,
            focused: self.focused_row_target().map(|(_, path)| path),
            address_editing: self.address_editing,
        });
        self.jobs.request_link_probe(tab_id, probe_gen, link);
        self.pending_sync.repaint_main = true;
    }

    fn is_opening_shortcut(&self) -> bool {
        let current = self.pending_probes.get(&self.active_tab().tab_id);
        self.link_open
            .as_ref()
            .is_some_and(|open| current == Some(&open.probe_gen))
    }

    fn handle_link_resolved(&mut self, tab_id: u64, probe_gen: u64, folder: Option<WidePath>) {
        if !self.end_tab_probe(tab_id, probe_gen) {
            return;
        }
        let Some(open) = self.link_open.take_if(|o| o.probe_gen == probe_gen) else {
            return;
        };
        self.pending_sync.repaint_main = true;
        let moved_on = self.active_tab().tab_id != tab_id
            || self.in_modal_prompt
            || self.inline_mode.is_some()
            || (self.address_editing && !open.address_editing)
            || self.focused_row_target().map(|(_, path)| path) != open.focused;
        if moved_on {
            return;
        }
        match (folder.map(Location::FsPath), open.how) {
            (Some(folder), LinkOpenIn::ThisTab) => {
                self.start_navigation(self.active_tab, folder, None, None);
            }
            (Some(folder), LinkOpenIn::NewTab) => self.open_tab(folder, false),
            (Some(folder), LinkOpenIn::NewWindow) => launch_new_window_at(&folder),
            (None, LinkOpenIn::ThisTab) => self.open_file_smart(&open.link, false),
            (None, LinkOpenIn::NewTab | LinkOpenIn::NewWindow) => {
                self.status_banner_notice = Some(format!(
                    "\"{}\" does not lead to an available folder.",
                    open.link.display_name()
                ));
            }
        }
    }

    /// The place a reopened tab had could not be read: look for the nearest folder that is left.
    fn find_reopen_fallback(&mut self, tab_idx: usize) {
        let tab_id = self.tabs[tab_idx].tab_id;
        let original = self.tabs[tab_idx].logical_location.clone();
        let (Location::FsPath(path) | Location::Archive { archive: path, .. }) = &original else {
            return;
        };
        let path = path.clone();
        let probe_gen = self.begin_tab_probe(tab_id);
        self.jobs.request_tab_probe(tab_id, &path, move || {
            let (resolved, notice) = resolve_reopen_location(&original);
            JobEvent::ReopenResolved {
                tab_id,
                probe_gen,
                original,
                resolved,
                notice,
            }
        });
    }

    fn handle_reopen_resolved(
        &mut self,
        tab_id: u64,
        probe_gen: u64,
        original: &Location,
        resolved: Location,
        notice: Option<String>,
    ) {
        if !self.end_tab_probe(tab_id, probe_gen) || resolved == *original {
            return;
        }
        let Some(tab_idx) = self.tabs.iter().position(|t| t.tab_id == tab_id) else {
            return;
        };
        let tab = &mut self.tabs[tab_idx];
        tab.saved_filter.clear();
        tab.saved_focused_key = None;
        let refresh = InPlaceRefreshState {
            history_cursor: None,
            filter_text: String::new(),
            sort: tab.saved_sort,
            selected_keys: HashSet::new(),
            focused_key: None,
            top_anchor_key: None,
            keep_focused_visible: true,
        };
        if tab_idx == self.active_tab {
            self.suppress_edit_change = true;
            set_window_text_str(self.edit_filter, "");
            self.suppress_edit_change = false;
            self.status_banner_notice = notice;
        }
        self.start_navigation_inner(tab_idx, resolved, None, None, Some(refresh), true);
    }

    fn handle_address_probe_result(&mut self, probe: AddressProbeResult) {
        if self.pending_probes.get(&probe.tab_id).copied() != Some(probe.probe_gen) {
            return;
        }
        self.pending_probes.remove(&probe.tab_id);
        let Some(tab_idx) = self.tabs.iter().position(|t| t.tab_id == probe.tab_id) else {
            return;
        };
        if probe.reveal_key.is_some() && is_archive_path(&probe.input_path).is_some() {
            self.start_navigation(
                tab_idx,
                Location::Archive {
                    archive: probe.input_path,
                    inner: String::new(),
                },
                None,
                None,
            );
            return;
        }
        self.start_navigation(
            tab_idx,
            Location::FsPath(probe.resolved_dir),
            probe.reveal_key,
            None,
        );
    }

    fn start_navigation(
        &mut self,
        tab_idx: usize,
        target: Location,
        reveal_key: Option<EntryKey>,
        history_move: Option<usize>,
    ) {
        self.start_navigation_inner(tab_idx, target, reveal_key, history_move, None, true);
    }

    fn start_in_place_refresh(&mut self, tab_idx: usize, silent: bool) {
        if tab_idx >= self.tabs.len() {
            return;
        }
        if self.tabs[tab_idx].is_showing_search_results()
            || (self.tabs[tab_idx].search_subfolders
                && !self.tabs[tab_idx].saved_filter.trim().is_empty())
        {
            self.tabs[tab_idx].last_dirty = false;
            self.tabs[tab_idx].needs_reconcile = false;
            if let Some(ref mut base) = self.tabs[tab_idx].saved_base_view {
                base.is_dirty = true;
            }
            if tab_idx == self.active_tab {
                let text = self.tabs[tab_idx].saved_filter.clone();
                self.apply_filter_text(text);
            } else {
                self.tabs[tab_idx].last_dirty = true;
            }
            return;
        }
        if self.can_refresh_off_screen(tab_idx) {
            let parked = self.tabs[tab_idx].parked_reveal.take();
            let reveal = self.refresh.take().and_then(|r| r.reveal).or(parked);
            self.start_off_screen_refresh(!silent, reveal);
            return;
        }
        let existing_pending_refresh = self.tabs[tab_idx].pending_refresh.clone();
        if tab_idx == self.active_tab {
            self.read_active_list_state();
        }
        let history_cursor = self.tabs[tab_idx].history_cursor;
        let tab_saved_sort = self.tabs[tab_idx].saved_sort;
        let refresh = if let Some(prev) = existing_pending_refresh {
            prev
        } else if let Some(ref view) = self.tabs[tab_idx].committed {
            let safe_sort = if view.sort.column == SortColumn::Folder {
                if tab_saved_sort.column == SortColumn::Folder {
                    SortSpec::default()
                } else {
                    tab_saved_sort
                }
            } else {
                view.sort
            };
            let r = InPlaceRefreshState {
                history_cursor,
                filter_text: view.filter_text.clone(),
                sort: safe_sort,
                selected_keys: view.selected_keys.clone(),
                focused_key: view.focused_key.clone(),
                top_anchor_key: view.top_anchor_key.clone(),
                keep_focused_visible: view.keep_focused_visible,
            };
            self.tabs[tab_idx].update_current_history_snapshot();
            r
        } else {
            let tab = &self.tabs[tab_idx];
            let safe_sort = if tab.saved_sort.column == SortColumn::Folder {
                SortSpec::default()
            } else {
                tab.saved_sort
            };
            InPlaceRefreshState {
                history_cursor: tab.history_cursor,
                filter_text: tab.saved_filter.clone(),
                sort: safe_sort,
                selected_keys: tab.saved_selection_sample.iter().cloned().collect(),
                focused_key: tab.saved_focused_key.clone(),
                top_anchor_key: tab.saved_top_anchor_key.clone(),
                keep_focused_visible: tab.saved_keep_focused_visible,
            }
        };
        self.tabs[tab_idx].last_dirty = false;
        self.tabs[tab_idx].needs_reconcile = false;
        let loc = self.tabs[tab_idx].visible_location().clone();
        self.start_navigation_inner(tab_idx, loc, None, None, Some(refresh), !silent);
    }

    /// Copy the list control's selection, focus and scroll position into the active tab's view.
    /// Does nothing while the control does not show that whole view yet (rows are still arriving,
    /// or a sync is on its way), because its rows would then name other files or miss some. This
    /// relies on `lv_sync` being queued as soon as the active view or its rows are replaced.
    fn read_active_list_state(&mut self) {
        if self.proj_pending
            || self.pending_sync.lv_sync.is_some()
            || self.listview.suppressing_sel_events
        {
            return;
        }
        if let Some(ref mut view) = self.tabs[self.active_tab].committed
            && !view.is_streaming
            && !matches!(view.location, Location::ThisPc)
        {
            self.listview.read_selected_rows_into_model(view);
        }
    }

    /// Whether the tab shows a complete list that can stay on screen during a refresh. A first
    /// visit, an unfinished load, an error page and search results do not: the folder is then loaded
    /// into the list directly.
    fn can_refresh_off_screen(&self, tab_idx: usize) -> bool {
        let tab = &self.tabs[tab_idx];
        tab_idx == self.active_tab
            && tab.pending.is_none()
            && tab.error.is_none()
            && !tab.search_in_progress
            && !tab.is_showing_search_results()
            && tab.committed.as_ref().is_some_and(|v| !v.is_streaming)
    }

    /// Read the active tab's folder again off screen. Selection, focus and position are kept,
    /// unless there is an item to reveal.
    fn start_off_screen_refresh(&mut self, by_user: bool, reveal: Option<PendingReveal>) {
        let idx = self.active_tab;
        let tab = &mut self.tabs[idx];
        tab.last_dirty = false;
        tab.needs_reconcile = false;
        let tab_id = tab.tab_id;
        let target = tab.visible_location().clone();
        self.refresh_generation += 1;
        let generation = self.refresh_generation;
        self.refresh = Some(OffScreenRefresh {
            tab_id,
            generation,
            started: Instant::now(),
            snapshot: Arc::new(new_snapshot_for(&target)),
            projected_for: None,
            projection: 0,
            reveal,
            by_user,
            show_status: false,
            changed_again: false,
            rerun_now: false,
        });
        self.jobs.cancel_tab(tab_id | REFRESH_JOB_BIT);
        self.attach_watcher_for_active_tab();
        if by_user {
            unsafe {
                SetTimer(Some(self.hwnd), IDT_PENDING_OVERLAY, 150, None);
            }
        }
        if let Some(ref m) = self.metrics {
            m.record("refresh_start", Some(tab_id), Some(generation), None, None);
        }
        if matches!(target, Location::ThisPc) {
            self.maybe_refresh_drives(false);
        }
        let fake = if self.fake_target.as_ref() == Some(&target) {
            self.fake_mode.clone()
        } else {
            None
        };
        self.jobs
            .request_read(tab_id | REFRESH_JOB_BIT, generation, target, fake);
    }

    /// Give up the tab's off-screen refresh. The tab stays marked as changed, so that the refresh
    /// is made up for when its list is used again.
    fn drop_off_screen_refresh(&mut self, tab_idx: usize) {
        let tab_id = self.tabs[tab_idx].tab_id;
        if self.refresh.take_if(|r| r.tab_id == tab_id).is_some() {
            self.jobs.cancel_tab(tab_id | REFRESH_JOB_BIT);
            self.tabs[tab_idx].last_dirty = true;
        }
    }

    /// The active tab's folder changed on disk. `urgent` skips the wait after the last load: the
    /// user is waiting for the result of their own action.
    fn active_folder_changed(&mut self, urgent: bool) {
        let idx = self.active_tab;
        let tab = &mut self.tabs[idx];
        if tab.is_showing_search_results() || tab.search_in_progress {
            tab.last_dirty = false;
            if let Some(ref mut b) = tab.saved_base_view {
                b.is_dirty = true;
            }
        } else if tab.pending.is_some() || tab.committed.as_ref().is_some_and(|c| c.is_streaming) {
            tab.dirty_during_pending = true;
        } else if let Some(ref mut refresh) = self.refresh {
            if urgent {
                refresh.rerun_now = true;
            } else {
                refresh.changed_again = true;
            }
        } else if self.inline_mode.is_some() {
            tab.needs_reconcile = true;
        } else if urgent {
            self.start_in_place_refresh(idx, true);
        } else {
            self.refresh_when_due(idx);
        }
    }

    /// Refresh the active tab now, or once the wait after its last load is over. The timer makes
    /// sure that the last change is always picked up.
    fn refresh_when_due(&mut self, tab_idx: usize) {
        let tab = &mut self.tabs[tab_idx];
        tab.last_dirty = true;
        if tab_idx != self.active_tab {
            return;
        }
        let wait = self
            .refresh_not_before
            .filter(|(tab_id, _)| *tab_id == tab.tab_id)
            .map_or(Duration::ZERO, |(_, at)| {
                at.saturating_duration_since(Instant::now())
            });
        if wait.is_zero() {
            self.start_in_place_refresh(tab_idx, true);
        } else {
            unsafe {
                SetTimer(
                    Some(self.hwnd),
                    IDT_REFRESH_DUE,
                    wait.as_millis() as u32 + 1,
                    None,
                );
            }
        }
    }

    fn note_load_finished(&mut self, tab_id: u64, started: Instant) {
        let wait = started
            .elapsed()
            .saturating_mul(REFRESH_WAIT_FACTOR)
            .min(REFRESH_WAIT_MAX);
        self.refresh_not_before = Some((tab_id, Instant::now() + wait));
    }

    /// The filter of the active tab's list, and what its rows have to be made for.
    fn active_projection_inputs(&self) -> Option<(CompiledQuery, ProjectionInputs)> {
        let tab = self.active_tab();
        let view = tab.committed.as_ref()?;
        let query = CompiledQuery::compile(&view.filter_text, tab.search_regex)
            .unwrap_or_else(|_| CompiledQuery::empty());
        let show_protected = self.settings.show_protected_system;
        let inputs = ProjectionInputs::new(
            &query,
            view.show_hidden,
            show_protected,
            view.sort,
            self.folder_sizes.get(&tab.tab_id),
        );
        Some((query, inputs))
    }

    /// Whether the active tab's rows match its sort, filter and visibility settings. They do not
    /// if a projection got lost, failed, or was not requested in the background.
    fn active_rows_are_current(&self) -> bool {
        let tab = self.active_tab();
        let Some((_, wanted)) = self.active_projection_inputs() else {
            return false;
        };
        // More folder sizes may have become known after the rows were sorted by them.
        !wanted.by_folder_sizes
            && tab
                .committed
                .as_ref()
                .is_some_and(|v| v.stats.made_for.as_ref() == Some(&wanted))
    }

    fn handle_refresh_read_event(&mut self, ev: ReadEvent) {
        let (ReadEvent::Batch { nav_gen, .. }
        | ReadEvent::End { nav_gen, .. }
        | ReadEvent::Failure { nav_gen, .. }) = ev;
        let limits = self.limits;
        let Some(refresh) = self.refresh.as_mut().filter(|r| r.generation == nav_gen) else {
            if let Some(ref m) = self.metrics {
                m.record_drop();
            }
            return;
        };
        match ev {
            ReadEvent::Batch { batch, .. } => {
                // Past the limit the snapshot records why it is cut off, as in a first load.
                let _ = Arc::make_mut(&mut refresh.snapshot).append_batch(&batch, limits);
            }
            ReadEvent::End { .. } => {
                Arc::make_mut(&mut refresh.snapshot).is_complete = true;
                let snapshot = Arc::clone(&refresh.snapshot);
                if self.set_refresh_aside() {
                    return;
                }
                let unchanged = self
                    .active_tab()
                    .committed
                    .as_ref()
                    .is_some_and(|v| same_listing(&v.snapshot, &snapshot));
                if unchanged && self.active_rows_are_current() {
                    self.finish_refresh(None);
                } else {
                    self.request_refresh_projection();
                }
            }
            ReadEvent::Failure { title, detail, .. } => {
                let started = refresh.started;
                self.refresh = None;
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), IDT_PENDING_OVERLAY);
                }
                let tab = self.active_tab_mut();
                let tab_id = tab.tab_id;
                tab.error = Some(NavError {
                    target: tab.visible_location().clone(),
                    title,
                    detail,
                    can_go_back: true,
                    after_partial: false,
                });
                self.note_load_finished(tab_id, started);
                self.refresh_chrome_and_overlays();
                announce_accessibility(self.hwnd);
            }
        }
    }

    /// Drop a finished refresh that must not replace the list now: search results are on screen,
    /// or a name is being edited in a row. Each is followed by a refresh of its own.
    fn set_refresh_aside(&mut self) -> bool {
        let inline = self.inline_mode.is_some();
        let tab = self.active_tab_mut();
        if tab.is_showing_search_results() || tab.search_in_progress {
            if let Some(ref mut base) = tab.saved_base_view {
                base.is_dirty = true;
            }
        } else if inline {
            tab.needs_reconcile = true;
        } else {
            return false;
        }
        self.refresh = None;
        true
    }

    fn request_refresh_projection(&mut self) {
        let Some((query, inputs)) = self.active_projection_inputs() else {
            self.refresh = None;
            return;
        };
        let Some(ref mut refresh) = self.refresh else {
            return;
        };
        refresh.projection += 1;
        self.jobs.request_projection_with_context(
            refresh.tab_id | REFRESH_JOB_BIT,
            refresh.generation,
            refresh.projection,
            Arc::clone(&refresh.snapshot),
            query,
            inputs.show_hidden,
            inputs.show_protected,
            inputs.sort,
            self.folder_sizes
                .get(&refresh.tab_id)
                .cloned()
                .map(Arc::new),
            None,
        );
        refresh.projected_for = Some(inputs);
    }

    fn handle_refresh_projection(&mut self, pres: crate::jobs::ProjectionResult) {
        let current = self.active_projection_inputs().map(|(_, inputs)| inputs);
        let Some(refresh) = self
            .refresh
            .as_ref()
            .filter(|r| r.generation == pres.nav_gen && r.projection == pres.view_rev)
        else {
            return;
        };
        let up_to_date = refresh.projected_for == current;
        if self.set_refresh_aside() {
            return;
        }
        if up_to_date {
            self.finish_refresh(Some((pres.ordered_indices, pres.stats)));
        } else {
            // The user sorted or filtered in the meantime.
            self.request_refresh_projection();
        }
    }

    /// Swap in the refreshed listing with its projected rows, or only end the refresh if there is
    /// nothing new (`None`).
    fn finish_refresh(&mut self, projected: Option<(Vec<u32>, ProjectionStats)>) {
        self.read_active_list_state();
        let Some(refresh) = self.refresh.take() else {
            return;
        };
        let idx = self.active_tab;
        let tab = &mut self.tabs[idx];
        let Some(ref mut view) = tab.committed else {
            return;
        };
        let reveal = refresh
            .reveal
            .filter(|r| r.selection_before == view.selected_keys)
            .map(|r| r.state);
        let swapped = projected.is_some();
        let revealed = reveal.is_some();
        let count = refresh.snapshot.len();
        if let Some(reveal) = reveal {
            view.selected_keys = reveal.selected_keys;
            view.focused_key = reveal.focused_key;
            view.top_anchor_key = reveal.top_anchor_key;
            view.keep_focused_visible = reveal.keep_focused_visible;
        }
        view.is_dirty = false;
        if let Some((ordered_indices, stats)) = projected {
            swap_listing(view, refresh.snapshot, ordered_indices, stats);
            tab.view_rev += 1;
            self.proj_pending = false;
            self.cancel_pending_click_rename();
        }
        if let Some(ref m) = self.metrics {
            let event = if swapped {
                "refresh_swap"
            } else {
                "refresh_unchanged"
            };
            m.record(
                event,
                Some(refresh.tab_id),
                Some(refresh.generation),
                Some(count),
                None,
            );
        }
        if swapped || refresh.by_user {
            self.thumb_failed.clear();
        }
        if swapped || revealed {
            self.sync_active_view_to_listview(true, false);
            self.refresh_chrome_and_overlays();
            announce_accessibility(self.hwnd);
            self.pending_sync.force_update_window = true;
        } else if refresh.by_user {
            self.request_visible_thumbnails();
        }
        if refresh.by_user {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), IDT_PENDING_OVERLAY);
            }
            self.pending_sync.repaint_main = true;
        }
        self.note_load_finished(refresh.tab_id, refresh.started);
        if refresh.rerun_now {
            self.start_in_place_refresh(idx, true);
        } else if refresh.changed_again {
            self.refresh_when_due(idx);
        }
    }

    /// Refresh the active tab, which shows the folder already, and then select and show an item.
    fn start_reveal_refresh(&mut self, refresh: InPlaceRefreshState, arm_overlay: bool) {
        let idx = self.active_tab;
        if self.can_refresh_off_screen(idx) {
            self.read_active_list_state();
            let Some(ref mut view) = self.tabs[idx].committed else {
                return;
            };
            let selection_before = view.selected_keys.clone();
            // The filter is set here, once: the user may type another one before the swap.
            if view.filter_text != refresh.filter_text {
                view.filter_text = refresh.filter_text.clone();
                self.request_tab_projection(idx);
            }
            let reveal = PendingReveal {
                state: refresh,
                selection_before,
            };
            self.tabs[idx].parked_reveal = None;
            self.start_off_screen_refresh(false, Some(reveal));
        } else {
            let tab = &mut self.tabs[idx];
            let target = tab.visible_location().clone();
            // The folder replaces search results for good, with the list kept from before them.
            tab.clear_search_runtime_state();
            self.start_navigation_inner(idx, target, None, None, Some(refresh), arm_overlay);
        }
    }

    fn start_navigation_inner(
        &mut self,
        tab_idx: usize,
        target: Location,
        reveal_key: Option<EntryKey>,
        history_move: Option<usize>,
        pending_refresh: Option<InPlaceRefreshState>,
        arm_overlay: bool,
    ) {
        let is_active = tab_idx == self.active_tab;
        self.drop_off_screen_refresh(tab_idx);
        if is_active {
            self.cancel_pending_click_rename();
        }
        if is_active && pending_refresh.is_none() {
            self.close_quicklook();
            if !self.tabs[tab_idx].is_showing_search_results() {
                self.read_active_list_state();
            }
        }
        let tab = &mut self.tabs[tab_idx];
        if pending_refresh.is_none() {
            tab.update_current_history_snapshot();
        }
        tab.nav_gen += 1;
        let nav_gen = tab.nav_gen;
        let tab_id = tab.tab_id;
        if pending_refresh.is_none() {
            self.folder_sizes.remove(&tab_id);
            self.jobs.cancel_folder_sizes(tab_id);
            if is_active {
                self.listview.clear_folder_sizes();
            }
        }
        if is_active
            && self.settings.sync_tree_to_folder
            && let Location::FsPath(ref wp) = target
            && let Some(hitem) = self.treeview.find_node_hitem_for_path(wp)
        {
            self.treeview.select_and_reveal_hitem(hitem);
        }
        let focus_was_in_list = {
            let foc = unsafe { GetFocus() };
            foc == self.listview.hwnd || foc == self.this_pc_view.hwnd
        };

        self.pending_probes.remove(&tab_id);
        self.jobs.cancel_tab(tab_id);
        if is_active {
            self.thumb_pending.clear();
            self.thumb_failed.clear();
            self.shell_prop_pending.clear();
        }
        let tab = &mut self.tabs[tab_idx];
        tab.error = None;
        tab.dirty_during_pending = false;
        tab.pending_refresh = pending_refresh;
        tab.parked_reveal = None;
        if tab.pending_refresh.is_none() {
            tab.clear_search_runtime_state();
        }
        if history_move.is_none() && tab.pending_refresh.is_none() {
            tab.saved_sort = resolve_folder_sort_for_target(&self.settings, &target);
        }
        tab.pending = Some(PendingNav {
            generation: nav_gen,
            target: target.clone(),
            reveal_key,
            is_history_move: history_move,
            show_overlay: false,
            focus_was_in_list,
        });

        if let Some(ref m) = self.metrics {
            m.record("nav_start", Some(tab_id), Some(nav_gen), None, None);
        }

        if tab_idx == self.active_tab {
            self.treeview.set_active_location(&target);
            self.pending_sync.repaint_tv = true;
            self.refresh_chrome_and_overlays();
            self.attach_watcher_for_active_tab();
            if arm_overlay {
                unsafe {
                    SetTimer(Some(self.hwnd), IDT_PENDING_OVERLAY, 150, None);
                }
            } else {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), IDT_PENDING_OVERLAY);
                }
            }
        }

        if matches!(target, Location::ThisPc) {
            self.maybe_refresh_drives(false);
        }
        let fake = if self.fake_target.as_ref() == Some(&target) {
            self.fake_mode.clone()
        } else {
            None
        };
        self.proj_pending = false;
        self.load_started = Some((tab_id, nav_gen, Instant::now()));
        self.jobs.request_read(tab_id, nav_gen, target, fake);
        if !is_active {
            // Any read cancels the running property batch, also one for the active tab.
            self.shell_prop_pending.clear();
            self.request_visible_shell_props();
        }
    }

    fn attach_watcher_for_active_tab(&mut self) {
        let target_dir = self.active_tab().visible_location().as_fs_path().cloned();
        if self.watched_dir == target_dir {
            return;
        }
        self.watcher.take();
        self.watched_dir = target_dir.clone();
        if let Some(dir) = target_dir
            && self.fake_mode.is_none()
        {
            self.watcher = self.jobs.start_watcher(dir);
        }
    }

    fn handle_job_event(&mut self, ev: JobEvent) {
        match ev {
            JobEvent::Read(rev) => self.handle_read_event(rev),
            JobEvent::Projection(pres) => self.handle_projection_result(pres),
            JobEvent::ProjectionFailed {
                tab_id,
                nav_gen,
                view_rev,
            } => self.handle_projection_failed(tab_id, nav_gen, view_rev),
            JobEvent::Search(sev) => self.handle_search_event(sev),
            JobEvent::IconResolved(mut info) => {
                self.jobs.clear_pending_icon(&info.ext_key, info.dpi);
                let hicon = info.take_hicon();
                let is_drive_xl = info.ext_key.starts_with("drive_xl:");
                let is_tree_icon =
                    info.ext_key.starts_with("tree:") || info.ext_key.starts_with("tree_special:");
                if is_tree_icon {
                    let _ = self.treeview.register_resolved_icon(&info.ext_key, hicon);
                } else if !is_drive_xl {
                    let _ = self.listview.register_resolved_icon(&info.ext_key, hicon);
                }
                self.icon_cache.insert(
                    std::mem::take(&mut info.ext_key),
                    info.dpi,
                    std::mem::take(&mut info.type_name),
                    hicon,
                );
                if is_drive_xl {
                    self.sync_this_pc_view();
                } else if !is_tree_icon {
                    self.pending_sync.repaint_lv = true;
                }
            }
            JobEvent::KnownFolders(seeds) => {
                if !self.settings.pins_seeded {
                    self.seed_default_pins(&seeds);
                }
            }
            JobEvent::DrivesLoaded(drives) => {
                self.handle_drives_loaded(drives);
            }
            JobEvent::ThumbnailReady {
                tab_id,
                nav_gen,
                key,
                width,
                height,
                pixels,
            } => {
                self.handle_thumbnail_ready(
                    tab_id,
                    nav_gen,
                    &key,
                    width,
                    height,
                    pixels.as_deref(),
                );
            }
            JobEvent::EjectFinished { root, message } => {
                self.handle_eject_finished(&root, message.as_deref());
            }
            JobEvent::TreeChildren(res) => {
                self.treeview.handle_children_loaded(res);
                self.request_missing_tree_icons();
            }
            JobEvent::WatcherDirty { path } => {
                self.handle_watcher_dirty(&path);
            }
            JobEvent::WatcherUnavailable { path } => {
                self.handle_watcher_unavailable(&path);
            }
            JobEvent::ArchiveTempExtracted {
                tab_id,
                request,
                intent: ArchiveTempIntent::QuickLook,
                ..
            } if !self.jobs.accept_archive_preview(request)
                || self.active_tab().tab_id != tab_id => {}
            JobEvent::ArchiveTempExtracted {
                tab_id: _,
                request,
                archive,
                inner_paths,
                intent,
                result,
            } => match result {
                Ok(temp_paths) => match intent {
                    ArchiveTempIntent::Open => {
                        if let Some(temp_path) = temp_paths.first() {
                            self.open_file_smart(temp_path, true);
                        }
                    }
                    ArchiveTempIntent::Copy => {
                        if !temp_paths.is_empty() {
                            self.self_clipboard_write = true;
                            if let Err(msg) = write_clipboard_files(self.hwnd, &temp_paths, false) {
                                self.self_clipboard_write = false;
                                self.deferred_ui = Some(DeferredUiAction::MessageError {
                                    title: "Clipboard".to_string(),
                                    msg,
                                });
                            } else {
                                self.cut_paths.clear();
                                self.status_banner_notice = Some(format!(
                                    "Copied {} item(s) from archive.",
                                    temp_paths.len()
                                ));
                                self.refresh_chrome_only();
                            }
                        }
                    }
                    ArchiveTempIntent::QuickLook => {
                        if let Some(temp_path) = temp_paths.into_iter().next() {
                            if let Some(ref ql) = self.quicklook {
                                ql.show_item(&temp_path, false, "Open");
                            } else {
                                self.deferred_ui = Some(DeferredUiAction::OpenQuickLook {
                                    target: temp_path,
                                    is_dir: false,
                                    label: "Open",
                                });
                            }
                        }
                    }
                },
                Err(ArchiveError::PasswordRequired) => {
                    self.quicklook_message(intent, &inner_paths, "This archive needs a password");
                    self.deferred_ui = Some(DeferredUiAction::ArchivePasswordPrompt {
                        archive,
                        inner_paths,
                        intent,
                        request,
                        wrong_prev: false,
                    });
                }
                Err(ArchiveError::WrongPassword) => {
                    self.archive_passwords
                        .remove(&archive.to_string_lossy().to_lowercase());
                    self.quicklook_message(intent, &inner_paths, "Incorrect archive password");
                    self.deferred_ui = Some(DeferredUiAction::ArchivePasswordPrompt {
                        archive,
                        inner_paths,
                        intent,
                        request,
                        wrong_prev: true,
                    });
                }
                Err(ArchiveError::Cancelled) => {}
                Err(ArchiveError::Other(msg))
                    if self.quicklook_message(intent, &inner_paths, &msg) => {}
                Err(ArchiveError::Other(msg)) => {
                    let title = match intent {
                        ArchiveTempIntent::Open => "Open Archive Item",
                        ArchiveTempIntent::Copy => "Copy from archive",
                        ArchiveTempIntent::QuickLook => "Quick Look",
                    };
                    self.deferred_ui = Some(DeferredUiAction::MessageError {
                        title: title.to_string(),
                        msg,
                    });
                }
            },
            JobEvent::FolderRecoveryProbed {
                tab_id,
                nav_gen,
                original_path,
                target,
            } => {
                if self.active_tab().matches_generation(tab_id, nav_gen) {
                    if let Some(target_loc) = target {
                        self.status_banner_notice = Some(format!(
                            "\"{}\" is no longer available.",
                            original_path.display_name()
                        ));
                        let active = self.active_tab;
                        self.start_navigation(active, target_loc, None, None);
                    } else {
                        if let Some(ref mut c) = self.active_tab_mut().committed {
                            c.is_dirty = true;
                        }
                        self.pending_sync.repaint_main = true;
                    }
                }
            }
            JobEvent::LinkResolved {
                tab_id,
                probe_gen,
                folder,
            } => self.handle_link_resolved(tab_id, probe_gen, folder),
            JobEvent::ReopenResolved {
                tab_id,
                probe_gen,
                original,
                resolved,
                notice,
            } => self.handle_reopen_resolved(tab_id, probe_gen, &original, resolved, notice),
            JobEvent::BreadcrumbChildrenLoaded {
                req_gen,
                parent_dir,
                sep_rect,
                children,
                has_more,
            } => {
                if req_gen == self.breadcrumb_req_gen {
                    self.breadcrumb_cancel = None;
                    self.show_breadcrumb_children_popup(
                        children,
                        Some(parent_dir),
                        has_more,
                        sep_rect,
                    );
                }
            }
            JobEvent::FolderSizeComputed {
                tab_id,
                nav_gen,
                key,
                bytes,
            } => {
                if self.jobs.is_current_folder_size_run(tab_id, nav_gen) {
                    self.folder_sizes
                        .entry(tab_id)
                        .or_default()
                        .insert(key.clone(), bytes);
                    if self.active_tab().tab_id == tab_id {
                        self.listview.upsert_folder_size(key, bytes);
                        self.pending_sync.repaint_lv = true;
                    }
                }
            }
            JobEvent::FolderSizesDone { tab_id, nav_gen } => {
                if self.active_tab().tab_id == tab_id
                    && self.jobs.is_current_folder_size_run(tab_id, nav_gen)
                {
                    self.status_banner_notice = Some("Folder sizes updated.".to_string());
                    // Re-sort if currently sorted by Size so computed folder sizes sort accurately.
                    let should_resort = self
                        .active_tab()
                        .committed
                        .as_ref()
                        .is_some_and(|v| v.sort.column == SortColumn::Size);
                    if should_resort {
                        let tab_idx = self.active_tab;
                        self.request_tab_projection(tab_idx);
                        if self.refresh.as_ref().is_some_and(|r| r.projection > 0) {
                            self.request_refresh_projection();
                        }
                    }
                    self.pending_sync.repaint_lv = true;
                    self.pending_sync.repaint_main = true;
                }
            }
            JobEvent::ColumnsCatalogLoaded(catalog) => {
                let needs_rebuild = self
                    .listview
                    .active_columns
                    .iter()
                    .any(|c| matches!(c.kind, ActiveColumnKind::ShellProp(None)));
                self.column_catalog = catalog;
                self.column_catalog_loaded = true;
                if needs_rebuild {
                    let tab_ref = self.active_tab();
                    let is_recycle_bin = matches!(tab_ref.visible_location(), Location::RecycleBin);
                    let show_folder_col = tab_ref.is_showing_search_results() || is_recycle_bin;
                    let active_sort = tab_ref
                        .committed
                        .as_ref()
                        .map(|c| c.sort)
                        .unwrap_or(self.settings.default_sort);
                    self.sync_active_details_columns(
                        show_folder_col,
                        is_recycle_bin,
                        active_sort,
                        true,
                    );
                    self.layout_children();
                    self.pending_sync.repaint_lv = true;
                    self.request_visible_shell_props();
                }
            }
            JobEvent::ShellPropsReady {
                tab_id,
                nav_gen,
                items,
            } => {
                self.handle_shell_props_ready(tab_id, nav_gen, items);
            }
        }
    }

    fn sync_active_details_columns(
        &mut self,
        show_folder_col: bool,
        is_recycle_bin: bool,
        sort: SortSpec,
        force_rebuild: bool,
    ) {
        let mut desired_canon = self.settings.effective_details_columns();
        if show_folder_col {
            desired_canon.push(COL_FOLDER.to_string());
        }
        let matches_existing = !force_rebuild
            && self.listview.active_columns.len() == desired_canon.len()
            && self
                .listview
                .active_columns
                .iter()
                .zip(desired_canon.iter())
                .all(|(a, b)| a.canonical_name.eq_ignore_ascii_case(b));
        if matches_existing {
            return;
        }
        let cols: Vec<ActiveColumn> = desired_canon
            .iter()
            .map(|c| {
                if c.eq_ignore_ascii_case(COL_FOLDER) {
                    ActiveColumn::virtual_folder()
                } else {
                    ActiveColumn::from_descriptor(&resolve_descriptor_by_canonical(
                        c,
                        &self.column_catalog,
                    ))
                }
            })
            .collect();
        self.listview
            .rebuild_columns(cols, self.dpi.dpi, is_recycle_bin);
        self.shell_prop_pending.clear();
        apply_sort_header(self.listview.hwnd, sort, &self.listview.active_columns);
    }

    fn apply_details_columns(&mut self, cols: Vec<String>) {
        self.settings.details_columns = normalize_details_columns(&cols);
        self.dirty_settings.details_columns = true;
        self.request_settings_save();
        let tab_ref = self.active_tab();
        let is_recycle_bin = matches!(tab_ref.visible_location(), Location::RecycleBin);
        let show_folder_col = tab_ref.is_showing_search_results() || is_recycle_bin;
        let active_sort = tab_ref
            .committed
            .as_ref()
            .map(|c| c.sort)
            .unwrap_or(self.settings.default_sort);
        self.sync_active_details_columns(show_folder_col, is_recycle_bin, active_sort, true);
        self.layout_children();
        self.pending_sync.repaint_lv = true;
        self.request_visible_shell_props();
    }

    fn request_visible_shell_props(&mut self) {
        if self.settings.view_mode != FolderViewMode::Detailed
            || !self.listview.has_active_shell_prop_columns()
        {
            return;
        }
        let prop_keys = self.listview.active_shell_prop_keys();
        if prop_keys.is_empty() {
            return;
        }
        let needed_names: Vec<String> = prop_keys.iter().map(|(c, _)| c.clone()).collect();
        let total = self
            .active_tab()
            .committed
            .as_ref()
            .map(|v| v.ordered_indices.len())
            .unwrap_or(0);
        if total == 0 {
            return;
        }
        let range = self.listview.visible_row_end(total);
        let ext_end = (range.end + 8).min(total);
        let mut missing = HashSet::new();
        let mut want = Vec::new();
        {
            let Some(view) = self.active_tab().committed.as_ref() else {
                return;
            };
            if !matches!(view.location, Location::FsPath(_)) {
                return;
            }
            for row in range.start..ext_end {
                let Some(ei) = view.entry_index_at_row(row) else {
                    continue;
                };
                let rec = &view.snapshot.entries[ei];
                let key = thumb_cache_key(view, ei);
                if self.listview.has_shell_props_for_key(&key, &needed_names)
                    || !missing.insert(key.clone())
                    || want.len() >= 48
                {
                    continue;
                }
                let path = view.snapshot.entry_full_path(ei);
                want.push((
                    key,
                    path,
                    crate::model::entry::is_cloud_placeholder(rec.attrs),
                ));
            }
        }
        if want.is_empty() || shell_prop_batch_is_current(&self.shell_prop_pending, &missing) {
            return;
        }
        // This request cancels the previous batch, so only its own rows are pending now.
        self.shell_prop_pending = want.iter().map(|(key, _, _)| key.clone()).collect();
        let tab_id = self.active_tab().tab_id;
        let nav_gen = self.active_tab().nav_gen;
        self.jobs
            .request_shell_props(tab_id, nav_gen, prop_keys, want);
    }

    fn handle_shell_props_ready(
        &mut self,
        tab_id: u64,
        nav_gen: u64,
        items: Vec<(String, Vec<(String, String)>)>,
    ) {
        let current = self.active_tab().committed.as_ref().is_some_and(|_| {
            self.active_tab().tab_id == tab_id && self.active_tab().nav_gen == nav_gen
        });
        if !current {
            return;
        }
        let mut any_changed = false;
        for (key, values) in items {
            self.shell_prop_pending.remove(&key);
            if self.listview.install_shell_props(&key, values) {
                any_changed = true;
            }
        }
        if any_changed {
            self.pending_sync.repaint_lv = true;
        }
        self.request_visible_shell_props();
    }

    fn seed_default_pins(&mut self, seeds: &[KnownFolderSeed]) {
        if self.settings.pins.is_empty() {
            for s in seeds {
                self.settings.pins.push(PinEntry {
                    label: s.name.to_string(),
                    path: s.path.to_string_lossy(),
                });
            }
            self.settings.first_run_pins = self.settings.pins.clone();
        }
        self.settings.pins_seeded = true;
        self.dirty_settings.pins = true;
        let pins = self.settings.pins.clone();
        self.treeview.set_pins(&pins);
        self.request_missing_tree_icons();
        self.request_settings_save();
        self.schedule_jump_list(true);
    }

    fn request_missing_tree_icons(&mut self) {
        let dpi = self.dpi.dpi;
        let missing = self.treeview.collect_missing_icon_requests();
        for (cache_key, query_arg, is_special) in missing {
            if let Some((_, hicon)) = self.icon_cache.get(&cache_key, dpi) {
                let _ = self.treeview.register_resolved_icon(&cache_key, hicon);
            } else if is_special {
                self.jobs
                    .request_special_folder_icon(&cache_key, &query_arg, dpi);
            } else {
                self.jobs
                    .request_icon_path(&cache_key, &query_arg, true, dpi);
            }
        }
    }

    fn handle_drives_loaded(&mut self, drives: Vec<DriveInfo>) {
        let had_drives = !self.drives.is_empty();
        let old_tree: Vec<(WidePath, String)> = self
            .drives
            .iter()
            .map(|d| (d.root.clone(), d.tree_label()))
            .collect();
        let old_jump: Vec<(WidePath, String)> = self
            .drives
            .iter()
            .map(|d| (d.root.clone(), d.list_name()))
            .collect();
        self.drives = merge_drive_lists(&self.drives, &drives);
        let new_tree: Vec<(WidePath, String)> = self
            .drives
            .iter()
            .map(|d| (d.root.clone(), d.tree_label()))
            .collect();
        let new_jump: Vec<(WidePath, String)> = self
            .drives
            .iter()
            .map(|d| (d.root.clone(), d.list_name()))
            .collect();
        if !had_drives || new_tree != old_tree {
            self.treeview.set_drives(&self.drives);
            self.request_missing_tree_icons();
        }
        self.listview.set_drives(self.drives.clone());
        if matches!(self.active_tab().visible_location(), Location::ThisPc) {
            self.sync_this_pc_view();
            self.pending_sync.repaint_lv = true;
        }
        if !had_drives || new_jump != old_jump {
            self.schedule_jump_list(true);
        }
    }

    fn maybe_refresh_drives(&mut self, force: bool) {
        if force || drive_space_cache_expired(&self.drives, Instant::now(), DRIVE_SPACE_CACHE_TTL) {
            self.jobs.request_drives_discovery(force);
        }
    }

    fn sync_drive_space_refresh_timer(&mut self) {
        let want = self.window_active && self.this_pc_intended_visible;
        if want && !self.drive_space_timer_armed {
            let interval_ms = DRIVE_SPACE_CACHE_TTL.as_millis().min(u32::MAX as u128) as u32;
            unsafe {
                SetTimer(Some(self.hwnd), IDT_DRIVE_SPACE_REFRESH, interval_ms, None);
            }
            self.drive_space_timer_armed = true;
        } else if !want && self.drive_space_timer_armed {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), IDT_DRIVE_SPACE_REFRESH);
            }
            self.drive_space_timer_armed = false;
        }
    }

    fn schedule_jump_list(&mut self, immediate: bool) {
        if !self.shell_integrations {
            return;
        }
        let now = Instant::now();
        if !immediate
            && self
                .jump_list_at
                .is_some_and(|at| now.duration_since(at) < Duration::from_millis(2_000))
        {
            return;
        }
        if self.jump_list_posted {
            self.jump_list_again = true;
            return;
        }
        self.jump_list_posted = true;
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_APP_JUMPLIST, WPARAM(0), LPARAM(0));
        }
    }

    fn apply_jump_list_removals(&mut self, paths: &[String]) {
        if paths.is_empty() {
            return;
        }
        let before = self.settings.pins.len();
        self.settings.pins.retain(|pin| {
            !paths
                .iter()
                .any(|gone| crate::shell::jumplist::paths_equal_jump(&pin.path, gone))
        });
        if self.settings.pins.len() == before {
            return;
        }
        self.settings.pins_seeded = true;
        self.dirty_settings.pins = true;
        let pins = self.settings.pins.clone();
        self.treeview.set_pins(&pins);
        self.request_missing_tree_icons();
        self.pending_sync.repaint_tv = true;
        self.request_settings_save();
    }

    fn request_visible_thumbnails(&mut self) {
        if self.settings.view_mode != FolderViewMode::Thumbnails {
            return;
        }
        let total = self
            .active_tab()
            .committed
            .as_ref()
            .map(|view| view.ordered_indices.len())
            .unwrap_or(0);
        let range = self.listview.visible_row_end(total);
        let candidates = {
            let Some(view) = self.active_tab().committed.as_ref() else {
                return;
            };
            if !matches!(view.location, Location::FsPath(_)) {
                return;
            }
            let mut found = Vec::new();
            for row in range {
                if found.len() >= THUMB_SLOT_CAP {
                    break;
                }
                let Some(ei) = view.entry_index_at_row(row) else {
                    continue;
                };
                let rec = &view.snapshot.entries[ei];
                if rec.is_dir() {
                    continue;
                }
                let ext = String::from_utf16_lossy(view.snapshot.ext_slice(ei));
                if !shell_thumbnail_candidate(&ext, rec.size) {
                    continue;
                }
                let cloud_or_offline = is_cloud_or_offline_attrs(rec.attrs);
                let path = view.snapshot.entry_full_path(ei);
                let key = thumb_cache_key(view, ei);
                found.push((key, path, cloud_or_offline));
            }
            found
        };
        let mut visible_missing = HashSet::new();
        let mut want = Vec::new();
        for (key, path, cloud_or_offline) in candidates {
            if self.thumb_failed.contains(&key) || self.listview.has_thumbnail(&key) {
                continue;
            }
            visible_missing.insert(key.clone());
            if want.len() < 32 {
                want.push((key, path, cloud_or_offline));
            }
        }
        if want.is_empty() {
            self.thumb_pending.clear();
            return;
        }
        if !self.thumb_pending.is_empty()
            && self
                .thumb_pending
                .iter()
                .all(|key| visible_missing.contains(key))
        {
            return;
        }
        self.thumb_pending = want.iter().map(|(key, _, _)| key.clone()).collect();
        let tab_id = self.active_tab().tab_id;
        let nav_gen = self.active_tab().nav_gen;
        self.jobs.request_thumbnails(tab_id, nav_gen, want);
    }

    fn handle_thumbnail_ready(
        &mut self,
        tab_id: u64,
        nav_gen: u64,
        key: &str,
        width: u32,
        height: u32,
        pixels: Option<&[u8]>,
    ) {
        let current = self.active_tab().committed.as_ref().is_some_and(|_| {
            self.active_tab().tab_id == tab_id && self.active_tab().nav_gen == nav_gen
        });
        if !current {
            return;
        }
        self.thumb_pending.remove(key);
        let installed = pixels.is_some_and(|px| {
            width <= THUMB_EDGE
                && height <= THUMB_EDGE
                && self.listview.install_thumbnail(key, width, height, px)
        });
        if !installed {
            self.thumb_failed.insert(key.to_string());
        } else {
            self.pending_sync.repaint_lv = true;
        }
        self.request_visible_thumbnails();
    }

    fn handle_eject_finished(&mut self, root: &WidePath, message: Option<&str>) {
        self.eject_busy = false;
        if let Some(message) = message {
            self.status_banner_notice = Some(message.to_string());
            self.attach_watcher_for_active_tab();
        } else {
            let letter = crate::fs::drives::drive_letter(root).unwrap_or('?');
            self.status_banner_notice = Some(format!("Ejected {letter}:"));
            self.jobs.request_drives_discovery(true);
            if matches!(self.active_tab().visible_location(), Location::ThisPc) {
                let active = self.active_tab;
                self.start_in_place_refresh(active, true);
            } else {
                let on_drive = self
                    .active_tab()
                    .visible_location()
                    .as_fs_path()
                    .is_some_and(|path| {
                        path.is_same_or_descendant_of(root) || same_drive_letter(path, root)
                    });
                if on_drive {
                    let active = self.active_tab;
                    self.start_navigation(active, Location::ThisPc, None, None);
                }
            }
            for idx in 0..self.tabs.len() {
                if idx == self.active_tab {
                    continue;
                }
                let dirty_tab = matches!(self.tabs[idx].visible_location(), Location::ThisPc)
                    || self.tabs[idx]
                        .visible_location()
                        .as_fs_path()
                        .is_some_and(|path| {
                            path.is_same_or_descendant_of(root) || same_drive_letter(path, root)
                        });
                if dirty_tab {
                    self.tabs[idx].last_dirty = true;
                    if let Some(ref mut c) = self.tabs[idx].committed {
                        c.is_dirty = true;
                    }
                }
            }
        }
        self.layout_children();
        self.pending_sync.repaint_main = true;
    }

    fn queue_eject(&mut self, root: WidePath) {
        if self.eject_busy || self.deferred_ui.is_some() {
            return;
        }
        self.deferred_ui = Some(DeferredUiAction::ConfirmEject(root));
    }

    fn queue_unpin_path(&mut self, path: WidePath) {
        let s = path.to_string_lossy();
        if !self
            .pending_unpin_paths
            .iter()
            .any(|p| crate::shell::jumplist::paths_equal_jump(&p.to_string_lossy(), &s))
        {
            self.pending_unpin_paths.push(path);
        }
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_APP_UNPIN, WPARAM(0), LPARAM(0));
        }
    }

    fn drain_pending_unpins(&mut self) {
        let pending = std::mem::take(&mut self.pending_unpin_paths);
        if pending.is_empty() {
            return;
        }
        let before = self.settings.pins.len();
        self.settings.pins.retain(|pin| {
            !pending.iter().any(|path| {
                crate::shell::jumplist::paths_equal_jump(&pin.path, &path.to_string_lossy())
            })
        });
        if self.settings.pins.len() != before {
            self.persist_pins();
        }
    }

    fn handle_watcher_dirty(&mut self, path: &WidePath) {
        self.handle_folder_changed(path, false);
    }

    fn handle_folder_changed(&mut self, path: &WidePath, urgent: bool) {
        self.inactive_cache.mark_dirty_for_path(path);
        // Mark matching inactive tabs dirty; coalesce/refresh matching active tab while preserving anchor
        for idx in 0..self.tabs.len() {
            let matches = self.tabs[idx]
                .visible_location()
                .as_fs_path()
                .is_some_and(|wp| eq_ignore_ascii_case_u16(wp.as_slice(), path.as_slice()));
            if !matches {
                continue;
            }
            if idx != self.active_tab {
                self.tabs[idx].last_dirty = true;
                if let Some(ref mut c) = self.tabs[idx].committed {
                    c.is_dirty = true;
                }
                if let Some(ref mut b) = self.tabs[idx].saved_base_view {
                    b.is_dirty = true;
                }
            } else {
                self.active_folder_changed(urgent);
            }
        }
    }

    fn handle_watcher_unavailable(&mut self, path: &WidePath) {
        if self
            .active_tab()
            .visible_location()
            .as_fs_path()
            .is_some_and(|wp| eq_ignore_ascii_case_u16(wp.as_slice(), path.as_slice()))
        {
            self.watcher.take();
            self.watched_dir = None;
            let tab_id = self.active_tab().tab_id;
            let nav_gen = self.active_tab().nav_gen;
            if self.active_tab().committed.is_none() && self.reopened.get(&tab_id) == Some(&nav_gen)
            {
                // The failed read looks for another folder, and also drops the tab's old filter.
                return;
            }
            self.jobs
                .spawn_folder_recovery_probe(tab_id, nav_gen, path.clone());
        }
    }

    fn handle_read_event(&mut self, ev: ReadEvent) {
        let (tab_id, nav_gen) = match &ev {
            ReadEvent::Batch {
                tab_id, nav_gen, ..
            }
            | ReadEvent::End {
                tab_id, nav_gen, ..
            }
            | ReadEvent::Failure {
                tab_id, nav_gen, ..
            } => (*tab_id, *nav_gen),
        };
        if tab_id & REFRESH_JOB_BIT != 0 {
            self.handle_refresh_read_event(ev);
            return;
        }
        let Some(tab_idx) = self.tabs.iter().position(|t| t.tab_id == tab_id) else {
            if let Some(ref m) = self.metrics {
                m.record_drop();
            }
            return;
        };
        if !self.tabs[tab_idx].matches_generation(tab_id, nav_gen) {
            if let Some(ref m) = self.metrics {
                m.record_drop();
            }
            return;
        }

        match ev {
            ReadEvent::Batch { batch, .. } => {
                let is_first_commit = self.tabs[tab_idx].pending.is_some();
                if is_first_commit {
                    let pending = self.tabs[tab_idx].pending.take().unwrap();
                    if tab_idx == self.active_tab {
                        unsafe {
                            let _ = KillTimer(Some(self.hwnd), IDT_PENDING_OVERLAY);
                        }
                    }
                    let mut snap = new_snapshot_for(&pending.target);
                    let _ = snap.append_batch(&batch, self.limits);

                    let refresh_opt = self.tabs[tab_idx].pending_refresh.take();
                    let is_in_place = refresh_opt.is_some();
                    let (
                        sort,
                        filter_text,
                        selected_keys,
                        focused_key,
                        top_anchor_key,
                        keep_focused_visible,
                        skip_history,
                    ) = if let Some(refresh) = refresh_opt {
                        let skip_h = should_skip_history_on_refresh(
                            &refresh,
                            self.tabs[tab_idx].history.is_empty(),
                        );
                        self.tabs[tab_idx].history_cursor = refresh.history_cursor;
                        self.tabs[tab_idx].saved_sort = refresh.sort;
                        (
                            refresh.sort,
                            refresh.filter_text,
                            refresh.selected_keys,
                            refresh.focused_key,
                            refresh.top_anchor_key,
                            refresh.keep_focused_visible,
                            skip_h,
                        )
                    } else if let Some(h_idx) = pending.is_history_move
                        && let Some(he) = self.tabs[tab_idx].history.get(h_idx).cloned()
                    {
                        self.tabs[tab_idx].history_cursor = Some(h_idx);
                        self.tabs[tab_idx].saved_sort = he.sort;
                        self.tabs[tab_idx].search_subfolders = false;
                        if tab_idx == self.active_tab
                            && let Some(notice) = history_truncation_notice(he.selection_truncated)
                        {
                            self.status_banner_notice = Some(notice.to_string());
                        }
                        let mut set = HashSet::with_capacity(he.selection_sample.len());
                        for k in &he.selection_sample {
                            set.insert(k.clone());
                        }
                        (
                            he.sort,
                            he.filter_text,
                            set,
                            he.focused_key,
                            he.top_anchor_key,
                            he.keep_focused_visible,
                            true,
                        )
                    } else {
                        let mut set = HashSet::new();
                        if let Some(ref rk) = pending.reveal_key {
                            set.insert(rk.clone());
                        }
                        (
                            self.tabs[tab_idx].saved_sort,
                            String::new(),
                            set,
                            pending.reveal_key.clone(),
                            None,
                            true,
                            false,
                        )
                    };

                    let show_hidden = self.tabs[tab_idx].saved_show_hidden;
                    let show_protected = self.settings.show_protected_system;
                    let use_regex = self.tabs[tab_idx].search_regex;
                    let query = CompiledQuery::compile(&filter_text, use_regex)
                        .unwrap_or_else(|_| CompiledQuery::empty());
                    let (ordered_indices, stats) =
                        build_projection_query(&snap, &query, show_hidden, show_protected, sort);

                    // Without a focused item, the first row gets the focus once the list is sorted.
                    // The first row of this batch could end up anywhere.
                    let committed = CommittedView {
                        location: pending.target.clone(),
                        snapshot: Arc::new(snap),
                        ordered_indices,
                        base_sorted: None,
                        stats,
                        sort,
                        filter_text: filter_text.clone(),
                        show_hidden,
                        selected_keys,
                        focused_key,
                        top_anchor_key,
                        keep_focused_visible,
                        is_streaming: true,
                        is_dirty: false,
                    };

                    self.tabs[tab_idx].logical_location = pending.target.clone();
                    self.tabs[tab_idx].saved_filter = filter_text.clone();
                    self.tabs[tab_idx].committed = Some(committed);
                    self.tabs[tab_idx].error = None;
                    if tab_idx == self.active_tab {
                        self.tabs[tab_idx].last_dirty = false;
                    }
                    self.tabs[tab_idx].view_rev += 1;

                    if !skip_history
                        && pending.is_history_move.is_none()
                        && let Some(he) = self.tabs[tab_idx].snapshot_for_history()
                    {
                        self.tabs[tab_idx].record_committed_history(he);
                    }

                    if tab_idx == self.active_tab {
                        self.suppress_edit_change = true;
                        set_window_text_str(self.edit_filter, &filter_text);
                        self.suppress_edit_change = false;
                        self.sync_active_view_to_listview(true, !is_in_place);
                        self.refresh_chrome_and_overlays();
                        self.attach_watcher_for_active_tab();
                        if pending.focus_was_in_list {
                            self.pending_sync.focus_target = Some(self.active_list_hwnd());
                        }
                        self.pending_sync.force_update_window = true;
                        announce_accessibility(self.hwnd);
                        if let Some(ref m) = self.metrics {
                            let count = self.tabs[tab_idx]
                                .committed
                                .as_ref()
                                .map(|c| c.ordered_indices.len())
                                .unwrap_or(0);
                            m.record(
                                "first_page_painted",
                                Some(tab_id),
                                Some(nav_gen),
                                Some(count),
                                None,
                            );
                        }
                        if !self.defer_init_done {
                            unsafe {
                                let _ = PostMessageW(
                                    Some(self.hwnd),
                                    WM_APP_DEFER_INIT,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                        }
                    }
                } else {
                    let use_regex = self.tabs[tab_idx].search_regex;
                    if let Some(ref mut view) = self.tabs[tab_idx].committed {
                        let query = CompiledQuery::compile(&view.filter_text, use_regex)
                            .unwrap_or_else(|_| CompiledQuery::empty());
                        let snap_mut = Arc::make_mut(&mut view.snapshot);
                        let old_len = snap_mut.entries.len();
                        let cap_res = snap_mut.append_batch(&batch, self.limits);
                        let new_len = snap_mut.entries.len();
                        let show_protected = self.settings.show_protected_system;
                        let (mut extra_indices, extra_stats) = build_projection_range_query(
                            snap_mut,
                            old_len..new_len,
                            &query,
                            view.show_hidden,
                            show_protected,
                        );
                        view.ordered_indices.append(&mut extra_indices);
                        view.stats.total_visible += extra_stats.total_visible;
                        view.stats.hidden_only_count += extra_stats.hidden_only_count;
                        view.stats.matched_count = view.ordered_indices.len();
                        view.stats.made_for = None;

                        if cap_res.is_err() {
                            view.is_streaming = false;
                        }
                        if tab_idx == self.active_tab {
                            let count = view.ordered_indices.len();
                            let need_inv = old_len < 64;
                            self.pending_sync.lv_sync = Some(PendingLvSync {
                                count,
                                invalidate: need_inv,
                                reset_scroll: false,
                                sort: None,
                                selection: None,
                            });
                            self.pending_sync.repaint_main = true;
                        }
                    }
                }
            }
            ReadEvent::End { total_raw, .. } => {
                if let Some((_, _, started)) = self
                    .load_started
                    .take_if(|(id, g, _)| *id == tab_id && *g == nav_gen)
                    && tab_idx == self.active_tab
                {
                    self.note_load_finished(tab_id, started);
                }
                if let Some(pending) = self.tabs[tab_idx].pending.take() {
                    if tab_idx == self.active_tab {
                        unsafe {
                            let _ = KillTimer(Some(self.hwnd), IDT_PENDING_OVERLAY);
                        }
                    }
                    let refresh_opt = self.tabs[tab_idx].pending_refresh.take();
                    let (sort, filter_text, skip_history) = if let Some(refresh) = refresh_opt {
                        let skip_h = should_skip_history_on_refresh(
                            &refresh,
                            self.tabs[tab_idx].history.is_empty(),
                        );
                        self.tabs[tab_idx].history_cursor = refresh.history_cursor;
                        self.tabs[tab_idx].saved_sort = refresh.sort;
                        (refresh.sort, refresh.filter_text, skip_h)
                    } else if let Some(h_idx) = pending.is_history_move
                        && let Some(he) = self.tabs[tab_idx].history.get(h_idx).cloned()
                    {
                        self.tabs[tab_idx].history_cursor = Some(h_idx);
                        self.tabs[tab_idx].saved_sort = he.sort;
                        self.tabs[tab_idx].search_subfolders = false;
                        if tab_idx == self.active_tab
                            && let Some(notice) = history_truncation_notice(he.selection_truncated)
                        {
                            self.status_banner_notice = Some(notice.to_string());
                        }
                        (he.sort, he.filter_text, true)
                    } else {
                        (self.tabs[tab_idx].saved_sort, String::new(), false)
                    };
                    let mut snap = new_snapshot_for(&pending.target);
                    snap.is_complete = true;
                    let committed = CommittedView {
                        location: pending.target.clone(),
                        snapshot: Arc::new(snap),
                        ordered_indices: Vec::new(),
                        base_sorted: None,
                        stats: Default::default(),
                        sort,
                        filter_text: filter_text.clone(),
                        show_hidden: self.tabs[tab_idx].saved_show_hidden,
                        selected_keys: HashSet::new(),
                        focused_key: None,
                        top_anchor_key: None,
                        keep_focused_visible: true,
                        is_streaming: false,
                        is_dirty: false,
                    };
                    self.tabs[tab_idx].logical_location = pending.target;
                    self.tabs[tab_idx].saved_filter = filter_text.clone();
                    self.tabs[tab_idx].committed = Some(committed);
                    self.tabs[tab_idx].error = None;
                    if tab_idx == self.active_tab {
                        self.tabs[tab_idx].last_dirty = false;
                    }
                    self.tabs[tab_idx].view_rev += 1;
                    if !skip_history
                        && pending.is_history_move.is_none()
                        && let Some(he) = self.tabs[tab_idx].snapshot_for_history()
                    {
                        self.tabs[tab_idx].record_committed_history(he);
                    }
                    if tab_idx == self.active_tab {
                        self.suppress_edit_change = true;
                        set_window_text_str(self.edit_filter, &filter_text);
                        self.suppress_edit_change = false;
                        self.sync_active_view_to_listview(true, true);
                        self.refresh_chrome_and_overlays();
                        self.attach_watcher_for_active_tab();
                        announce_accessibility(self.hwnd);
                        self.pending_sync.force_update_window = true;
                        if let Some(ref m) = self.metrics {
                            m.record(
                                "first_page_painted",
                                Some(tab_id),
                                Some(nav_gen),
                                Some(0),
                                None,
                            );
                            m.record(
                                "enum_end",
                                Some(tab_id),
                                Some(nav_gen),
                                Some(total_raw),
                                None,
                            );
                            m.record(
                                "final_sorted_paint",
                                Some(tab_id),
                                Some(nav_gen),
                                Some(0),
                                None,
                            );
                        }
                        self.arm_bench_exit_if_needed();
                    }
                    if self.tabs[tab_idx].dirty_during_pending {
                        self.tabs[tab_idx].dirty_during_pending = false;
                        self.refresh_when_due(tab_idx);
                    }
                    return;
                }

                let end_action = if let Some(ref mut view) = self.tabs[tab_idx].committed {
                    let snap_mut = Arc::make_mut(&mut view.snapshot);
                    snap_mut.is_complete = true;
                    view.is_streaming = false;
                    let count = view.snapshot.len();
                    if count <= 64 {
                        if !view.selected_keys.is_empty() {
                            let mut visible_sel = HashSet::with_capacity(
                                view.selected_keys.len().min(view.ordered_indices.len()),
                            );
                            for &ei in &view.ordered_indices {
                                let k = view.snapshot.entry_key(ei as usize);
                                if view.selected_keys.contains(&k) {
                                    visible_sel.insert(k);
                                }
                            }
                            view.selected_keys = visible_sel;
                        }
                        let focused_survives = view.focused_key.as_ref().is_some_and(|fk| {
                            view.ordered_indices
                                .iter()
                                .any(|&ei| view.snapshot.entry_key(ei as usize) == *fk)
                        });
                        if !focused_survives && !view.ordered_indices.is_empty() {
                            let ei = view.ordered_indices[0] as usize;
                            view.focused_key = Some(view.snapshot.entry_key(ei));
                        }
                    }
                    if let Some(ref m) = self.metrics {
                        m.record("enum_end", Some(tab_id), Some(nav_gen), Some(count), None);
                    }
                    Some((
                        count,
                        view.ordered_indices.len(),
                        Arc::clone(&view.snapshot),
                        view.filter_text.clone(),
                        view.show_hidden,
                        view.sort,
                    ))
                } else {
                    None
                };

                if let Some((count, vis_count, snap, filter_text, show_hidden, sort)) = end_action {
                    if count <= 64 {
                        if tab_idx == self.active_tab {
                            self.sync_active_view_to_listview(true, false);
                            self.refresh_chrome_and_overlays();
                            announce_accessibility(self.hwnd);
                            self.pending_sync.force_update_window = true;
                            if let Some(ref m) = self.metrics {
                                m.record(
                                    "final_sorted_paint",
                                    Some(tab_id),
                                    Some(nav_gen),
                                    Some(vis_count),
                                    None,
                                );
                            }
                            self.arm_bench_exit_if_needed();
                        }
                    } else {
                        let use_regex = self.tabs[tab_idx].search_regex;
                        let query = CompiledQuery::compile(&filter_text, use_regex)
                            .unwrap_or_else(|_| CompiledQuery::empty());
                        self.tabs[tab_idx].view_rev += 1;
                        let rev = self.tabs[tab_idx].view_rev;
                        self.proj_pending = true;
                        let show_protected = self.settings.show_protected_system;
                        let fsizes = self.folder_sizes.get(&tab_id).cloned().map(Arc::new);
                        self.jobs.request_projection_with_context(
                            tab_id,
                            nav_gen,
                            rev,
                            snap,
                            query,
                            show_hidden,
                            show_protected,
                            sort,
                            fsizes,
                            None,
                        );
                    }
                }
                // Something changed while the list was loading. Show it sorted first, and only
                // then read the folder again.
                if std::mem::take(&mut self.tabs[tab_idx].dirty_during_pending) {
                    if tab_idx != self.active_tab
                        && let Some(ref mut c) = self.tabs[tab_idx].committed
                    {
                        c.is_dirty = true;
                    }
                    self.refresh_when_due(tab_idx);
                }
            }
            ReadEvent::Failure { title, detail, .. } => {
                if tab_idx == self.active_tab {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), IDT_PENDING_OVERLAY);
                    }
                }
                let pending = self.tabs[tab_idx].pending.take();
                let (target, after_partial) = if let Some(p) = pending {
                    (p.target, false)
                } else if let Some(ref mut view) = self.tabs[tab_idx].committed {
                    view.is_streaming = false;
                    (view.location.clone(), true)
                } else {
                    (self.tabs[tab_idx].logical_location.clone(), false)
                };
                let can_go_back =
                    self.tabs[tab_idx].committed.is_some() || self.tabs[tab_idx].can_go_back();
                self.tabs[tab_idx].error = Some(NavError {
                    target,
                    title,
                    detail,
                    can_go_back,
                    after_partial,
                });
                if tab_idx == self.active_tab {
                    self.refresh_chrome_and_overlays();
                    announce_accessibility(self.hwnd);
                }
                if self.reopened.get(&tab_id) == Some(&nav_gen) && !after_partial {
                    self.find_reopen_fallback(tab_idx);
                }
            }
        }
    }

    fn handle_projection_result(&mut self, pres: crate::jobs::ProjectionResult) {
        if pres.tab_id & REFRESH_JOB_BIT != 0 {
            self.handle_refresh_projection(pres);
            return;
        }
        let Some(tab_idx) = self.tabs.iter().position(|t| t.tab_id == pres.tab_id) else {
            return;
        };
        let tab = &mut self.tabs[tab_idx];
        if !tab.matches_generation(pres.tab_id, pres.nav_gen) || tab.view_rev != pres.view_rev {
            return;
        }
        if let Some(ref mut view) = tab.committed {
            // The first projection of a loaded listing: the selection may be older than it.
            let complete = view.snapshot.is_complete;
            let listing_changed = complete && view.base_sorted.is_none();
            view.ordered_indices = pres.ordered_indices;
            view.stats = pres.stats;
            if view.filter_text.is_empty()
                && view.snapshot.is_complete
                && let Some(made_for) = view.stats.made_for.clone()
            {
                view.base_sorted = Some((made_for, Arc::new(view.ordered_indices.clone())));
            }
            prune_selected_keys_to_visible(
                &view.snapshot,
                &view.ordered_indices,
                view.stats.total_visible,
                listing_changed,
                &mut view.selected_keys,
            );
            if complete && view.focused_key.is_none() && !view.ordered_indices.is_empty() {
                let ei = view.ordered_indices[0] as usize;
                view.focused_key = Some(view.snapshot.entry_key(ei));
            }
        }
        self.proj_pending = false;
        if tab_idx == self.active_tab {
            let count = self.tabs[tab_idx]
                .committed
                .as_ref()
                .map(|c| c.ordered_indices.len())
                .unwrap_or(0);
            self.sync_active_view_to_listview(true, false);
            self.refresh_chrome_and_overlays();
            announce_accessibility(self.hwnd);
            self.pending_sync.force_update_window = true;
            if let Some(ref m) = self.metrics {
                m.record(
                    "final_sorted_paint",
                    Some(pres.tab_id),
                    Some(pres.nav_gen),
                    Some(count),
                    None,
                );
            }
            self.arm_bench_exit_if_needed();
        }
    }

    /// Sorting the staged listing ended without a result. The old list stays in use.
    fn handle_refresh_projection_failed(&mut self, generation: u64, projection: u64) {
        let current = self.active_projection_inputs().map(|(_, inputs)| inputs);
        let Some(refresh) = self
            .refresh
            .as_ref()
            .filter(|r| r.generation == generation && r.projection == projection)
        else {
            return;
        };
        let up_to_date = refresh.projected_for == current;
        if self.set_refresh_aside() {
            return;
        }
        if !up_to_date {
            // The user sorted or filtered in the meantime, which may well work.
            self.request_refresh_projection();
            return;
        }
        // An item to reveal is given up too: the user may select another before the next refresh.
        let Some(refresh) = self.refresh.take() else {
            return;
        };
        unsafe {
            let _ = KillTimer(Some(self.hwnd), IDT_PENDING_OVERLAY);
        }
        let idx = self.active_tab;
        self.tabs[idx].last_dirty = true;
        self.note_load_finished(refresh.tab_id, refresh.started);
        self.status_banner_notice =
            Some("This list could not be refreshed. Press F5 to try again.".to_string());
        self.refresh_chrome_and_overlays();
        if refresh.rerun_now || refresh.changed_again {
            self.refresh_when_due(idx);
        }
    }

    /// Sorting or filtering ended without a result, so the rows stay as they were.
    fn handle_projection_failed(&mut self, tab_id: u64, nav_gen: u64, view_rev: u64) {
        if tab_id & REFRESH_JOB_BIT != 0 {
            self.handle_refresh_projection_failed(nav_gen, view_rev);
            return;
        }
        let Some(tab_idx) = self.tabs.iter().position(|t| t.tab_id == tab_id) else {
            return;
        };
        let tab = &mut self.tabs[tab_idx];
        if !tab.matches_generation(tab_id, nav_gen) || tab.view_rev != view_rev {
            return;
        }
        self.proj_pending = false;
        if tab_idx == self.active_tab {
            self.status_banner_notice = Some(
                "This list could not be sorted or filtered. Press F5 to try again.".to_string(),
            );
            self.refresh_chrome_and_overlays();
        } else if let Some(ref mut view) = tab.committed {
            view.is_dirty = true;
        }
    }

    fn handle_search_event(&mut self, ev: SearchEvent) {
        let (tab_id, nav_gen, search_gen) = match &ev {
            SearchEvent::Started {
                tab_id,
                nav_gen,
                search_gen,
                ..
            }
            | SearchEvent::Batch {
                tab_id,
                nav_gen,
                search_gen,
                ..
            }
            | SearchEvent::End {
                tab_id,
                nav_gen,
                search_gen,
                ..
            }
            | SearchEvent::Error {
                tab_id,
                nav_gen,
                search_gen,
                ..
            } => (*tab_id, *nav_gen, *search_gen),
        };
        let Some(tab_idx) = self.tabs.iter().position(|t| t.tab_id == tab_id) else {
            return;
        };
        if !self.tabs[tab_idx].matches_search_generation(tab_id, nav_gen, search_gen) {
            return;
        }

        match ev {
            SearchEvent::Started { backend, .. } => {
                let root_dir = match self.tabs[tab_idx].visible_location().as_fs_path().cloned() {
                    Some(wp) => wp,
                    None => return,
                };
                let tab = &mut self.tabs[tab_idx];
                tab.search_in_progress = true;
                tab.search_backend = Some(backend);
                tab.search_total_matches = None;
                tab.search_dirs_scanned = None;
                tab.search_truncated = false;
                tab.search_error = None;
                tab.search_error_is_regex = false;
                let snap = DirSnapshot::new_recursive(Arc::new(root_dir.clone()));
                let sort = tab.saved_sort;
                let filter_text = tab.saved_filter.clone();
                let show_hidden = tab.saved_show_hidden;
                tab.committed = Some(CommittedView {
                    location: Location::FsPath(root_dir),
                    snapshot: Arc::new(snap),
                    ordered_indices: Vec::new(),
                    base_sorted: None,
                    stats: Default::default(),
                    sort,
                    filter_text,
                    show_hidden,
                    selected_keys: HashSet::new(),
                    focused_key: None,
                    top_anchor_key: None,
                    keep_focused_visible: true,
                    is_streaming: true,
                    is_dirty: false,
                });
                tab.view_rev += 1;
                if tab_idx == self.active_tab {
                    self.sync_active_view_to_listview(true, true);
                    self.refresh_chrome_and_overlays();
                }
            }
            SearchEvent::Batch {
                backend,
                items,
                total_matches,
                dirs_scanned,
                ..
            } => {
                let tab = &mut self.tabs[tab_idx];
                tab.search_backend = Some(backend);
                if total_matches.is_some() {
                    tab.search_total_matches = total_matches;
                }
                if dirs_scanned.is_some() {
                    tab.search_dirs_scanned = dirs_scanned;
                }
                let mut became_non_empty = false;
                let mut new_count = 0usize;
                if let Some(ref mut view) = tab.committed {
                    let old_len = view.ordered_indices.len();
                    let snap_mut = Arc::make_mut(&mut view.snapshot);
                    for item in items {
                        let idx = snap_mut.entries.len();
                        if snap_mut.push_search_entry_with_times(
                            &item.rel_dir,
                            &item.name,
                            item.attrs,
                            item.reparse_tag,
                            item.size,
                            item.modified_ft,
                            item.created_ft,
                            item.accessed_ft,
                        ) {
                            view.ordered_indices.push(idx as u32);
                        }
                    }
                    view.stats.total_visible = snap_mut.entries.len();
                    view.stats.matched_count = view.ordered_indices.len();
                    new_count = view.ordered_indices.len();
                    if old_len == 0 && new_count > 0 {
                        sort_indices(snap_mut, &mut view.ordered_indices, view.sort);
                        let ei = view.ordered_indices[0] as usize;
                        view.focused_key = Some(snap_mut.entry_key(ei));
                        became_non_empty = true;
                    }
                }
                if tab_idx == self.active_tab {
                    if became_non_empty {
                        self.sync_active_view_to_listview(true, true);
                        self.refresh_chrome_and_overlays();
                    } else {
                        self.pending_sync.lv_sync = Some(PendingLvSync {
                            count: new_count,
                            invalidate: false,
                            reset_scroll: false,
                            sort: None,
                            selection: None,
                        });
                        self.pending_sync.repaint_main = true;
                    }
                }
            }
            SearchEvent::End {
                backend,
                total_matches,
                truncated,
                dirs_scanned,
                access_denied_dirs,
                ..
            } => {
                if tab_idx == self.active_tab && access_denied_dirs > 0 {
                    let noun = if access_denied_dirs == 1 {
                        "folder"
                    } else {
                        "folders"
                    };
                    self.status_banner_notice =
                        Some(format!("Skipped {access_denied_dirs} restricted {noun}"));
                }
                let end_proj = {
                    let tab = &mut self.tabs[tab_idx];
                    tab.search_in_progress = false;
                    tab.search_backend = Some(backend);
                    if total_matches.is_some() {
                        tab.search_total_matches = total_matches;
                    }
                    if dirs_scanned.is_some() {
                        tab.search_dirs_scanned = dirs_scanned;
                    }
                    tab.search_truncated = truncated;
                    if let Some(ref mut view) = tab.committed {
                        let snap_mut = Arc::make_mut(&mut view.snapshot);
                        snap_mut.is_complete = true;
                        view.is_streaming = false;
                        let count = view.ordered_indices.len();
                        if count <= 2_048 {
                            sort_indices(snap_mut, &mut view.ordered_indices, view.sort);
                            if view.focused_key.is_none() && !view.ordered_indices.is_empty() {
                                let ei = view.ordered_indices[0] as usize;
                                view.focused_key = Some(snap_mut.entry_key(ei));
                            }
                            None
                        } else {
                            tab.view_rev += 1;
                            Some((
                                tab.view_rev,
                                Arc::clone(&view.snapshot),
                                view.show_hidden,
                                view.sort,
                            ))
                        }
                    } else {
                        None
                    }
                };
                if let Some((rev, snap, show_hidden, sort)) = end_proj {
                    self.proj_pending = true;
                    // Entries in a recursive search snapshot are already matched; pass empty query to sort only.
                    let show_protected = self.settings.show_protected_system;
                    self.jobs.request_projection(
                        tab_id,
                        nav_gen,
                        rev,
                        snap,
                        CompiledQuery::empty(),
                        show_hidden,
                        show_protected,
                        sort,
                    );
                }
                if tab_idx == self.active_tab {
                    self.sync_active_view_to_listview(true, false);
                    self.refresh_chrome_and_overlays();
                    announce_accessibility(self.hwnd);
                } else {
                    let tid = self.tabs[tab_idx].tab_id;
                    let existing_base = self
                        .inactive_cache
                        .take_views(tid)
                        .and_then(|p| p.base_view);
                    let base = self.tabs[tab_idx].saved_base_view.take().or(existing_base);
                    let committed = self.tabs[tab_idx].committed.take();
                    self.inactive_cache.put_views(tid, committed, base);
                }
            }
            SearchEvent::Error { message, .. } => {
                let tab = &mut self.tabs[tab_idx];
                tab.search_in_progress = false;
                tab.search_error = Some(message);
                tab.search_error_is_regex = false;
                if let Some(ref mut view) = tab.committed {
                    view.is_streaming = false;
                }
                if tab_idx == self.active_tab {
                    self.refresh_chrome_and_overlays();
                } else {
                    let tid = self.tabs[tab_idx].tab_id;
                    let existing_base = self
                        .inactive_cache
                        .take_views(tid)
                        .and_then(|p| p.base_view);
                    let base = self.tabs[tab_idx].saved_base_view.take().or(existing_base);
                    let committed = self.tabs[tab_idx].committed.take();
                    self.inactive_cache.put_views(tid, committed, base);
                }
            }
        }
    }

    fn arm_bench_exit_if_needed(&self) {
        if let Some(ms) = self.bench_exit_after_settled_ms {
            if ms == 0 {
                unsafe {
                    let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            } else {
                unsafe {
                    SetTimer(Some(self.hwnd), IDT_BENCH_EXIT, ms, None);
                }
            }
        }
    }

    fn active_list_hwnd(&self) -> HWND {
        if self.this_pc_intended_visible {
            self.this_pc_view.hwnd
        } else {
            self.listview.hwnd
        }
    }

    fn remember_current_focus_child(&mut self) {
        let foc = unsafe { GetFocus() };
        let is_child = !foc.0.is_null() && unsafe { IsChild(self.hwnd, foc).as_bool() };
        if let Some(child) = should_remember_focused_child(foc, self.hwnd, is_child) {
            self.last_focused_child = Some(child);
        }
    }

    fn compute_restore_focus_target(&self) -> Option<HWND> {
        if unsafe { !IsWindowEnabled(self.hwnd).as_bool() || IsIconic(self.hwnd).as_bool() } {
            return None;
        }
        let hwnd_main = self.hwnd;
        let is_restorable = |h: HWND| is_restorable_child_hwnd(hwnd_main, h);
        let resolved = resolve_restore_focus_target(
            self.last_focused_child,
            self.focused_chrome_idx,
            hwnd_main,
            self.active_list_hwnd(),
            is_restorable,
        );
        if resolved != hwnd_main && is_restorable(resolved) {
            Some(resolved)
        } else {
            None
        }
    }

    fn sync_this_pc_view(&mut self) {
        let is_this_pc = self
            .active_tab()
            .committed
            .as_ref()
            .is_some_and(|v| matches!(v.location, Location::ThisPc));
        if !is_this_pc {
            self.this_pc_view.set_items(Vec::new());
            return;
        }
        let dpi = self.dpi.dpi;
        let Some(ref view) = self.active_tab().committed else {
            return;
        };
        let mut items = Vec::with_capacity(view.ordered_indices.len());
        for &ei_u32 in &view.ordered_indices {
            let ei = ei_u32 as usize;
            let rec = &view.snapshot.entries[ei];
            let name_u16 = view.snapshot.name_slice(ei);
            let root = WidePath::from_slice(name_u16);
            let letter = crate::fs::drives::drive_letter(&root).unwrap_or('?');
            let drive = self.drives.iter().find(|d| d.letter() == letter);
            let drive_type = drive.map(|d| d.drive_type).unwrap_or(rec.reparse_tag);
            let volume_name = drive.map(|d| d.volume_name.as_str()).unwrap_or("");
            let free = drive.and_then(|d| d.free_bytes);
            let total = drive.and_then(|d| d.total_bytes);
            let title = crate::fs::drives::format_drive_list_name(letter, volume_name, drive_type);
            let space = crate::fs::drives::format_drive_space(free, total);
            let subtitle = if !space.is_empty() {
                space
            } else {
                crate::fs::drives::drive_kind_name(drive_type).to_string()
            };
            let used_fraction = match (free, total) {
                (Some(f), Some(t)) if t > 0 => {
                    Some(((t.saturating_sub(f)) as f64 / (t as f64)).clamp(0.0, 1.0))
                }
                _ => None,
            };
            let ejectable = drive.is_some_and(eject_allowed);
            let key = view.snapshot.entry_key(ei);
            let selected = view.selected_keys.contains(&key);
            let focused = view.focused_key.as_ref() == Some(&key);

            let drive_str = root.to_string_lossy();
            let drive_root = if drive_str.ends_with('\\') {
                drive_str
            } else {
                format!("{drive_str}\\")
            };
            let xl_key = format!("drive_xl:{}", drive_root.to_ascii_lowercase());
            let icon = if let Some((_, h)) = self.icon_cache.get(&xl_key, dpi) {
                h
            } else {
                self.jobs
                    .request_extra_large_icon_path(&xl_key, &drive_root, true, dpi);
                let sm_key = format!("path:{}", drive_root.to_ascii_lowercase());
                self.icon_cache
                    .get(&sm_key, dpi)
                    .map(|(_, h)| h)
                    .unwrap_or_default()
            };

            items.push(ThisPcDriveItem {
                root,
                letter,
                title,
                subtitle,
                used_fraction,
                icon,
                ejectable,
                selected,
                focused,
            });
        }
        self.this_pc_view.set_items(items);
        self.pending_sync.repaint_this_pc = true;
    }

    fn handle_this_pc_action(&mut self, action: usize, idx_param: isize) {
        let is_this_pc = self
            .active_tab()
            .committed
            .as_ref()
            .is_some_and(|v| matches!(v.location, Location::ThisPc));
        if !is_this_pc {
            return;
        }
        match action {
            THIS_PC_ACT_SELECT_SINGLE => {
                let idx = idx_param.max(0) as usize;
                let active = self.active_tab;
                if let Some(ref mut view) = self.tabs[active].committed
                    && let Some(ei) = view.entry_index_at_row(idx)
                {
                    let key = view.snapshot.entry_key(ei);
                    view.selected_keys.clear();
                    view.selected_keys.insert(key.clone());
                    view.focused_key = Some(key);
                    self.this_pc_anchor_row = Some(idx);
                }
                self.sync_active_selection_only();
                self.refresh_chrome_only();
            }
            THIS_PC_ACT_TOGGLE_SELECT => {
                let idx = idx_param.max(0) as usize;
                let active = self.active_tab;
                if let Some(ref mut view) = self.tabs[active].committed
                    && let Some(ei) = view.entry_index_at_row(idx)
                {
                    let key = view.snapshot.entry_key(ei);
                    if !view.selected_keys.remove(&key) {
                        view.selected_keys.insert(key.clone());
                    }
                    view.focused_key = Some(key);
                    self.this_pc_anchor_row = Some(idx);
                }
                self.sync_active_selection_only();
                self.refresh_chrome_only();
            }
            THIS_PC_ACT_RANGE_SELECT | THIS_PC_ACT_EXTEND_FOCUS => {
                let idx = idx_param.max(0) as usize;
                let anchor = self.this_pc_anchor_row.unwrap_or(0);
                let active = self.active_tab;
                if let Some(ref mut view) = self.tabs[active].committed
                    && idx < view.ordered_indices.len()
                {
                    let lo = anchor.min(idx);
                    let hi = anchor.max(idx).min(view.ordered_indices.len() - 1);
                    view.selected_keys.clear();
                    for r in lo..=hi {
                        if let Some(ei) = view.entry_index_at_row(r) {
                            view.selected_keys.insert(view.snapshot.entry_key(ei));
                        }
                    }
                    if let Some(ei) = view.entry_index_at_row(idx) {
                        view.focused_key = Some(view.snapshot.entry_key(ei));
                    }
                }
                self.sync_active_selection_only();
                self.refresh_chrome_only();
            }
            THIS_PC_ACT_MOVE_FOCUS => {
                let idx = idx_param.max(0) as usize;
                let active = self.active_tab;
                if let Some(ref mut view) = self.tabs[active].committed
                    && let Some(ei) = view.entry_index_at_row(idx)
                {
                    view.focused_key = Some(view.snapshot.entry_key(ei));
                }
                self.sync_active_selection_only();
                self.refresh_chrome_only();
            }
            THIS_PC_ACT_CLEAR_SELECT => {
                let active = self.active_tab;
                if let Some(ref mut view) = self.tabs[active].committed {
                    view.selected_keys.clear();
                }
                self.sync_active_selection_only();
                self.refresh_chrome_only();
            }
            THIS_PC_ACT_SELECT_ALL => {
                self.select_all_visible();
            }
            THIS_PC_ACT_CONTEXT_SELECT if idx_param >= 0 => {
                let idx = idx_param as usize;
                let active = self.active_tab;
                if let Some(ref mut view) = self.tabs[active].committed
                    && let Some(ei) = view.entry_index_at_row(idx)
                {
                    let key = view.snapshot.entry_key(ei);
                    if !view.selected_keys.contains(&key) {
                        view.selected_keys.clear();
                        view.selected_keys.insert(key.clone());
                        self.this_pc_anchor_row = Some(idx);
                    }
                    view.focused_key = Some(key);
                }
                self.sync_active_selection_only();
                self.refresh_chrome_only();
            }
            THIS_PC_ACT_ACTIVATE if idx_param >= 0 => {
                let idx = idx_param as usize;
                let active = self.active_tab;
                if let Some(ref mut view) = self.tabs[active].committed
                    && let Some(ei) = view.entry_index_at_row(idx)
                {
                    let key = view.snapshot.entry_key(ei);
                    view.selected_keys.clear();
                    view.selected_keys.insert(key.clone());
                    view.focused_key = Some(key);
                    self.this_pc_anchor_row = Some(idx);
                }
                self.execute_command(Command::OpenFocused);
            }
            THIS_PC_ACT_MIDDLE_OPEN => {
                if idx_param >= 0
                    && let Some(item) = self.this_pc_view.item_at_idx(idx_param as usize)
                {
                    self.open_tab(Location::FsPath(item.root), false);
                }
            }
            THIS_PC_ACT_EJECT => {
                if idx_param >= 0
                    && let Some(item) = self.this_pc_view.item_at_idx(idx_param as usize)
                {
                    self.queue_eject(item.root);
                }
            }
            _ => {}
        }
    }

    fn sync_active_view_to_listview(&mut self, invalidate: bool, reset_scroll: bool) {
        let rev = self.tabs[self.active_tab].view_rev;
        self.listview.invalidate_cache(rev);
        if let Some(ref view) = self.tabs[self.active_tab].committed {
            let selection = Some(build_selection_sync_plan(view));
            self.pending_sync.lv_sync = Some(PendingLvSync {
                count: view.ordered_indices.len(),
                invalidate,
                reset_scroll,
                sort: Some(view.sort),
                selection,
            });
        } else {
            self.pending_sync.lv_sync = Some(PendingLvSync {
                count: 0,
                invalidate: true,
                reset_scroll: true,
                sort: None,
                selection: None,
            });
        }
        self.sync_this_pc_view();
    }

    fn sync_list_selection_for_context_click(&mut self, screen_pt: POINT) {
        if !self.list_view_intended_visible {
            return;
        }
        let lv_hwnd = self.listview.hwnd;
        let mut lv_pt = screen_pt;
        unsafe {
            let _ = ScreenToClient(lv_hwnd, &mut lv_pt);
        }
        let mut ht = LVHITTESTINFO {
            pt: lv_pt,
            ..Default::default()
        };
        let hit_msg = if self.settings.view_mode == FolderViewMode::Detailed {
            LVM_SUBITEMHITTEST
        } else {
            LVM_HITTEST
        };
        let hit_res = unsafe {
            SendMessageW(
                lv_hwnd,
                hit_msg,
                None,
                Some(LPARAM(&mut ht as *mut _ as isize)),
            )
            .0
        };
        let hit_row = if hit_res >= 0 {
            Some(hit_res as usize)
        } else {
            None
        };
        let idx = self.active_tab;
        let mut changed = false;
        if let Some(row) = hit_row {
            if let Some(ref mut view) = self.tabs[idx].committed
                && let Some(ei) = view.entry_index_at_row(row)
            {
                let key = view.snapshot.entry_key(ei);
                let win_state = unsafe {
                    SendMessageW(
                        lv_hwnd,
                        LVM_GETITEMSTATE,
                        Some(WPARAM(row)),
                        Some(LPARAM((LVIS_SELECTED.0 | LVIS_FOCUSED.0) as isize)),
                    )
                    .0 as u32
                };
                let win_selected = (win_state & LVIS_SELECTED.0) != 0;
                let win_focused = (win_state & LVIS_FOCUSED.0) != 0;
                let win_sel_count = unsafe {
                    SendMessageW(lv_hwnd, LVM_GETSELECTEDCOUNT, None, None)
                        .0
                        .max(0) as usize
                };
                if !view.selected_keys.contains(&key) {
                    view.selected_keys.clear();
                    view.selected_keys.insert(key.clone());
                    view.focused_key = Some(key);
                    changed = true;
                } else {
                    if view.focused_key.as_ref() != Some(&key) {
                        view.focused_key = Some(key);
                        changed = true;
                    }
                    if !win_selected || !win_focused || win_sel_count != view.selected_keys.len() {
                        changed = true;
                    }
                }
            }
        } else if let Some(ref mut view) = self.tabs[idx].committed {
            let win_sel_count = unsafe {
                SendMessageW(lv_hwnd, LVM_GETSELECTEDCOUNT, None, None)
                    .0
                    .max(0) as usize
            };
            if !view.selected_keys.is_empty() || view.focused_key.is_some() || win_sel_count > 0 {
                view.selected_keys.clear();
                view.focused_key = None;
                changed = true;
            }
        }
        if changed {
            self.sync_active_selection_only();
            self.refresh_chrome_only();
            self.pending_sync.repaint_lv = true;
            self.pending_sync.repaint_main = true;
            self.pending_sync.force_update_window = true;
        }
    }

    fn sync_active_selection_only(&mut self) {
        if let Some(ref view) = self.tabs[self.active_tab].committed {
            self.pending_sync.lv_sync = Some(PendingLvSync {
                count: view.ordered_indices.len(),
                invalidate: false,
                reset_scroll: false,
                sort: None,
                selection: Some(build_selection_only_plan(view)),
            });
        }
        self.sync_this_pc_view();
    }

    fn refresh_chrome_and_overlays(&mut self) {
        let (
            vis_loc,
            show_pending,
            show_error,
            show_search_error,
            show_searching_empty,
            show_empty_or_zero,
            err_back,
            zero_filtered,
            can_suggest_subfolders,
        ) = {
            let tab = self.active_tab();
            let sp = tab.pending.as_ref().is_some_and(|p| p.show_overlay);
            let se = tab.error.is_some();
            let sse = !sp && !se && tab.search_error.is_some();
            let sse_empty = !sp
                && !se
                && !sse
                && tab.search_in_progress
                && tab
                    .committed
                    .as_ref()
                    .is_none_or(|c| c.ordered_indices.is_empty());
            let sez = !sp
                && !se
                && !sse
                && !sse_empty
                && tab
                    .committed
                    .as_ref()
                    .is_some_and(|c| c.ordered_indices.is_empty() && !c.is_streaming);
            let eb = tab.error.as_ref().is_some_and(|e| e.can_go_back);
            let zf = sez
                && tab
                    .committed
                    .as_ref()
                    .is_some_and(|c| !c.filter_text.is_empty());
            let suggest_sub =
                zf && !tab.search_subfolders && tab.visible_location().as_fs_path().is_some();
            (
                tab.visible_location().clone(),
                sp,
                se,
                sse,
                sse_empty,
                sez,
                eb,
                zf,
                suggest_sub,
            )
        };
        let title = format_window_title(&vis_loc);
        self.pending_sync.title = Some(title);
        self.treeview.set_active_location(&vis_loc);
        self.pending_sync.repaint_tv = true;

        if self.address_editing && unsafe { GetFocus() } != self.edit_address {
            self.pending_sync.address_edit_text = Some(vis_loc.edit_string());
        }

        let show_overlay = show_pending
            || show_error
            || show_search_error
            || show_searching_empty
            || show_empty_or_zero;
        let show_this_pc = !show_overlay && matches!(vis_loc, Location::ThisPc);
        let was_this_pc = self.this_pc_intended_visible;
        let was_lv = self.list_view_intended_visible;
        self.list_view_intended_visible = !show_overlay && !show_this_pc;
        self.this_pc_intended_visible = show_this_pc;
        self.sync_drive_space_refresh_timer();
        self.pending_sync.lv_visible = Some(self.list_view_intended_visible);
        self.pending_sync.this_pc_visible = Some(show_this_pc);

        let cur_focus = unsafe { GetFocus() };
        if !show_overlay
            && ((was_this_pc && !show_this_pc && cur_focus == self.this_pc_view.hwnd)
                || (was_lv && !self.list_view_intended_visible && cur_focus == self.listview.hwnd)
                || (!was_lv
                    && self.list_view_intended_visible
                    && (cur_focus == self.hwnd || cur_focus.0.is_null())))
        {
            self.pending_sync.focus_target = Some(self.active_list_hwnd());
        }

        if show_pending || show_searching_empty {
            self.pending_sync.overlay_primary = Some(("Cancel".to_string(), true));
            self.pending_sync.overlay_secondary = Some(("Retry".to_string(), false));
        } else if show_error {
            self.pending_sync.overlay_primary = Some(("Back".to_string(), err_back));
            self.pending_sync.overlay_secondary = Some(("Retry".to_string(), true));
        } else if show_search_error {
            self.pending_sync.overlay_primary = Some(("Clear filter".to_string(), true));
            self.pending_sync.overlay_secondary = Some(("Retry".to_string(), false));
        } else if zero_filtered {
            self.pending_sync.overlay_primary = Some(("Clear filter".to_string(), true));
            self.pending_sync.overlay_secondary =
                Some(("Search subfolders".to_string(), can_suggest_subfolders));
        } else {
            self.pending_sync.overlay_primary = Some(("Cancel".to_string(), false));
            self.pending_sync.overlay_secondary = Some(("Retry".to_string(), false));
        }

        self.layout_children();
        self.pending_sync.repaint_main = true;
    }

    /// Applies filter text that was typed a moment ago and still waits for the timer. It belongs
    /// to the tab it was typed in, so this comes before another tab gets the text box.
    fn apply_waiting_filter(&mut self) {
        if unsafe { KillTimer(Some(self.hwnd), IDT_FILTER_DEBOUNCE) }.is_err() {
            return;
        }
        let text = get_window_text_string(self.edit_filter);
        if self.active_tab().saved_filter != text {
            self.read_active_list_state();
            self.apply_filter_text(text);
        }
    }

    fn park_tab_in_inactive_cache(&mut self, old_idx: usize) {
        self.apply_waiting_filter();
        self.tabs[old_idx].last_focused_region = if unsafe { GetFocus() } == self.treeview.hwnd {
            FocusRegion::Tree
        } else {
            FocusRegion::List
        };
        self.tabs[old_idx].needs_reconcile = true;
        if let Some(ref mut refresh) = self.refresh {
            self.tabs[old_idx].parked_reveal = refresh.reveal.take();
        }
        self.drop_off_screen_refresh(old_idx);
        self.read_active_list_state();
        let tab = &mut self.tabs[old_idx];
        if let Some(ref view) = tab.committed {
            if view.sort.column != SortColumn::Folder {
                tab.saved_sort = view.sort;
            }
            tab.saved_filter = view.filter_text.clone();
            tab.saved_show_hidden = view.show_hidden;
            tab.saved_focused_key = view.focused_key.clone();
            tab.saved_top_anchor_key = view.top_anchor_key.clone();
            tab.saved_keep_focused_visible = view.keep_focused_visible;
            tab.saved_selection_truncated = view.selected_keys.len() > MAX_HISTORY_SELECTION_KEYS;
            tab.saved_selection_sample = view
                .selected_keys
                .iter()
                .take(MAX_HISTORY_SELECTION_KEYS)
                .cloned()
                .collect();
        }
        tab.update_current_history_snapshot();
        let tid = tab.tab_id;
        let base_view = tab.saved_base_view.take();
        if !tab.search_in_progress {
            let committed = tab.committed.take();
            self.inactive_cache.put_views(tid, committed, base_view);
        } else if base_view.is_some() {
            self.inactive_cache.put_views(tid, None, base_view);
        }
        // What is still being sorted or filtered is not for the list that is shown next.
        self.proj_pending = false;
    }

    fn activate_tab(&mut self, new_idx: usize) {
        self.active_tab = new_idx;
        self.thumb_pending.clear();
        self.thumb_failed.clear();
        self.shell_prop_pending.clear();
        self.jobs.cancel_thumbnails();
        self.jobs.cancel_shell_props();
        let tab_id = self.tabs[new_idx].tab_id;
        if let Some(sizes) = self.folder_sizes.get(&tab_id).cloned() {
            self.listview.set_folder_sizes(sizes);
        } else {
            self.listview.clear_folder_sizes();
        }
        let mut hidden_diverged = false;
        if let Some(mut parked) = self.inactive_cache.take_views(tab_id) {
            if self.tabs[new_idx].committed.is_none()
                && let Some(mut view) = parked.committed.take()
            {
                if view.is_dirty {
                    self.tabs[new_idx].last_dirty = true;
                }
                if view.show_hidden != self.settings.show_hidden {
                    view.show_hidden = self.settings.show_hidden;
                    hidden_diverged = true;
                }
                self.tabs[new_idx].committed = Some(view);
            }
            if self.tabs[new_idx].saved_base_view.is_none()
                && let Some(base) = parked.base_view.take()
            {
                self.tabs[new_idx].saved_base_view = Some(base);
            }
        }
        self.tabs[new_idx].saved_show_hidden = self.settings.show_hidden;
        if let Some(ref mut view) = self.tabs[new_idx].committed
            && view.show_hidden != self.settings.show_hidden
        {
            view.show_hidden = self.settings.show_hidden;
            hidden_diverged = true;
        }
        if hidden_diverged {
            // The list control still shows the previous tab, and its selection must not be read.
            self.sync_active_view_to_listview(true, false);
            self.request_tab_projection(new_idx);
        }
        if self.settings.sync_tree_to_folder
            && let Some(wp) = self.tabs[new_idx].visible_location().as_fs_path().cloned()
            && let Some(hitem) = self.treeview.find_node_hitem_for_path(&wp)
        {
            self.treeview.select_and_reveal_hitem(hitem);
        }

        let filter_txt = self.tabs[new_idx].saved_filter.clone();
        self.suppress_edit_change = true;
        set_window_text_str(self.edit_filter, &filter_txt);
        self.suppress_edit_change = false;
        self.set_address_editing(false);

        // A folder that is still loading was opened in the background, or left before it said so.
        // The branches below start the timer themselves if they load the folder.
        let list_gets_focus = self.tabs[new_idx].last_focused_region == FocusRegion::List;
        if let Some(ref mut pend) = self.tabs[new_idx].pending {
            pend.focus_was_in_list = list_gets_focus;
            unsafe {
                SetTimer(Some(self.hwnd), IDT_PENDING_OVERLAY, 150, None);
            }
        } else {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), IDT_PENDING_OVERLAY);
            }
        }

        if self.tabs[new_idx].committed.is_some() {
            self.sync_active_view_to_listview(true, false);
            self.refresh_chrome_and_overlays();
            self.attach_watcher_for_active_tab();
            if (self.tabs[new_idx].last_dirty || self.tabs[new_idx].needs_reconcile)
                && self.tabs[new_idx].pending.is_none()
                && !self.tabs[new_idx].is_showing_search_results()
                && !self.tabs[new_idx].search_in_progress
            {
                self.start_in_place_refresh(new_idx, true);
            } else if self.tabs[new_idx].last_dirty
                && self.tabs[new_idx].is_showing_search_results()
                && !self.tabs[new_idx].search_in_progress
            {
                self.tabs[new_idx].last_dirty = false;
                let text = self.tabs[new_idx].saved_filter.clone();
                self.apply_filter_text(text);
            }
        } else if self.tabs[new_idx].pending.is_none() {
            if self.tabs[new_idx].search_subfolders
                && !self.tabs[new_idx].saved_filter.trim().is_empty()
            {
                let text = self.tabs[new_idx].saved_filter.clone();
                self.apply_filter_text(text);
            } else {
                if let Some(notice) =
                    history_truncation_notice(self.tabs[new_idx].saved_selection_truncated)
                {
                    self.status_banner_notice = Some(notice.to_string());
                }
                self.start_in_place_refresh(new_idx, false);
            }
        } else {
            self.sync_active_view_to_listview(true, false);
            self.refresh_chrome_and_overlays();
            self.attach_watcher_for_active_tab();
        }
        let target_focus = match self.tabs[new_idx].last_focused_region {
            FocusRegion::Tree if self.tree_rect.right > self.tree_rect.left => self.treeview.hwnd,
            _ => self.active_list_hwnd(),
        };
        self.pending_sync.focus_target = Some(target_focus);
        if matches!(self.tabs[new_idx].visible_location(), Location::ThisPc) {
            self.maybe_refresh_drives(false);
        }
    }

    fn cancel_drag_tab_hover(&mut self) {
        if self.drag_hover_tab_id.take().is_some() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), IDT_DRAG_TAB_HOVER);
            }
        }
    }

    fn update_drag_chrome_hover(&mut self, screen_pt: Option<POINT>) {
        let hovered_tab_idx = screen_pt.and_then(|mut pt| {
            unsafe {
                let _ = ScreenToClient(self.hwnd, &mut pt);
            }
            self.chrome.hit_test_tab(pt.x, pt.y)
        });
        let new_hover = hovered_tab_idx.map(ChromeTarget::Tab);
        let should_update_hover =
            new_hover.is_some() || matches!(self.hover_target, Some(ChromeTarget::Tab(_)));
        if should_update_hover && self.hover_target != new_hover {
            self.hover_target = new_hover;
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
        let hovered_tab_info =
            hovered_tab_idx.and_then(|idx| self.tabs.get(idx).map(|t| (idx, t.tab_id)));
        match resolve_drag_tab_hover_transition(
            self.drag_hover_tab_id,
            hovered_tab_info,
            self.active_tab,
        ) {
            DragTabHoverAction::Start(tab_id) => {
                self.drag_hover_tab_id = Some(tab_id);
                unsafe {
                    SetTimer(Some(self.hwnd), IDT_DRAG_TAB_HOVER, DRAG_TAB_HOVER_MS, None);
                }
            }
            DragTabHoverAction::Cancel => {
                self.cancel_drag_tab_hover();
            }
            DragTabHoverAction::Keep => {}
        }
    }

    fn switch_to_tab(&mut self, new_idx: usize) {
        if new_idx >= self.tabs.len() || new_idx == self.active_tab || !self.finish_inline_edit() {
            return;
        }
        self.cancel_drag_tab_hover();
        self.cancel_pending_click_rename();
        self.close_quicklook();
        let old_idx = self.active_tab;
        self.park_tab_in_inactive_cache(old_idx);
        self.activate_tab(new_idx);
    }

    fn open_tab(&mut self, loc: Location, switch_immediately: bool) {
        self.open_tab_with_reveal(loc, None, switch_immediately);
    }

    fn open_tab_with_reveal(
        &mut self,
        loc: Location,
        reveal_key: Option<EntryKey>,
        switch_immediately: bool,
    ) {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let sort = resolve_folder_sort_for_target(&self.settings, &loc);
        let tab = TabState::new(id, loc.clone(), sort, self.settings.show_hidden);
        self.tabs.push(tab);
        let new_idx = self.tabs.len() - 1;
        if reveal_key.is_some() {
            self.start_navigation(new_idx, loc, reveal_key, None);
            if switch_immediately {
                self.switch_to_tab(new_idx);
            } else {
                self.refresh_chrome_and_overlays();
            }
        } else if switch_immediately {
            self.switch_to_tab(new_idx);
        } else {
            self.refresh_chrome_and_overlays();
            self.start_navigation(new_idx, loc, None, None);
        }
    }

    fn close_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() || (idx == self.active_tab && !self.finish_inline_edit()) {
            return;
        }
        self.cancel_drag_tab_hover();
        if self.tabs.len() == 1 {
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            return;
        }
        self.drop_off_screen_refresh(idx);
        if idx == self.active_tab {
            self.close_quicklook();
            self.apply_waiting_filter();
            self.read_active_list_state();
            self.proj_pending = false;
        }
        let record = build_closed_tab_record(&self.tabs[idx]);
        self.closed_tabs.push_back(record);
        while self.closed_tabs.len() > MAX_CLOSED_TABS {
            self.closed_tabs.pop_front();
        }

        let closed_id = self.tabs[idx].tab_id;
        self.pending_probes.remove(&closed_id);
        self.reopened.remove(&closed_id);
        self.folder_sizes.remove(&closed_id);
        self.jobs.cancel_tab(closed_id);
        self.jobs.cancel_folder_sizes(closed_id);
        self.inactive_cache.remove(closed_id);
        self.tabs.remove(idx);

        if idx == self.active_tab {
            let next_active = idx.min(self.tabs.len() - 1);
            self.activate_tab(next_active);
        } else if idx < self.active_tab {
            self.active_tab -= 1;
            self.refresh_chrome_and_overlays();
        } else {
            self.refresh_chrome_and_overlays();
        }
    }

    fn execute_command(&mut self, cmd: Command) {
        self.cancel_pending_click_rename();
        if !self.finish_inline_edit() {
            return;
        }
        match cmd {
            Command::NewTab => {
                self.open_tab(new_tab_default_location(), true);
            }
            Command::NewWindow => {
                let loc = self.active_tab().visible_location();
                launch_new_window_at(loc);
            }
            Command::CloseTab => {
                self.close_tab(self.active_tab);
            }
            Command::NextTab => {
                if self.tabs.len() > 1 {
                    let next = (self.active_tab + 1) % self.tabs.len();
                    self.switch_to_tab(next);
                }
            }
            Command::PrevTab => {
                if self.tabs.len() > 1 {
                    let prev = if self.active_tab == 0 {
                        self.tabs.len() - 1
                    } else {
                        self.active_tab - 1
                    };
                    self.switch_to_tab(prev);
                }
            }
            Command::SelectTabIndex(idx) => {
                if idx < self.tabs.len() {
                    self.switch_to_tab(idx);
                }
            }
            Command::SelectLastTab => {
                if !self.tabs.is_empty() {
                    self.switch_to_tab(self.tabs.len() - 1);
                }
            }
            Command::Back => {
                let tab_id = self.active_tab().tab_id;
                if self.active_tab().pending.is_some() || self.pending_probes.contains_key(&tab_id)
                {
                    self.execute_command(Command::CancelPending);
                    return;
                }
                if let Some(c) = self.active_tab().history_cursor
                    && c > 0
                {
                    let target = self.active_tab().history[c - 1].location.clone();
                    self.start_navigation(self.active_tab, target, None, Some(c - 1));
                }
            }
            Command::Forward => {
                let len = self.active_tab().history.len();
                if let Some(c) = self.active_tab().history_cursor
                    && c + 1 < len
                {
                    let target = self.active_tab().history[c + 1].location.clone();
                    self.start_navigation(self.active_tab, target, None, Some(c + 1));
                }
            }
            Command::Up => {
                if let Some(parent) = self.active_tab().visible_location().parent() {
                    let reveal = self
                        .active_tab()
                        .visible_location()
                        .as_fs_path()
                        .map(|wp| EntryKey::from_slice(wp.file_name_u16()));
                    self.start_navigation(self.active_tab, parent, reveal, None);
                }
            }
            Command::Refresh => {
                if matches!(self.active_tab().visible_location(), Location::ThisPc) {
                    self.maybe_refresh_drives(true);
                }
                self.start_in_place_refresh(self.active_tab, false);
            }
            Command::CancelPending => {
                let tab_id = self.tabs[self.active_tab].tab_id;
                self.cancel_tab_address_probe(tab_id);
                let tab = &mut self.tabs[self.active_tab];
                if tab.pending.is_none()
                    && let Some(refresh) = self.refresh.as_ref().filter(|r| r.by_user)
                {
                    let started = refresh.started;
                    let changed = refresh.changed_again || refresh.rerun_now;
                    self.drop_off_screen_refresh(self.active_tab);
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), IDT_PENDING_OVERLAY);
                    }
                    if changed {
                        // Nothing else would show the change that came in meanwhile.
                        self.note_load_finished(tab_id, started);
                        self.refresh_when_due(self.active_tab);
                    }
                    self.pending_sync.repaint_main = true;
                    return;
                }
                if let Some(pending) = tab.pending.take() {
                    tab.pending_refresh = None;
                    tab.dirty_during_pending = false;
                    tab.nav_gen += 1;
                    self.jobs.cancel_tab(tab.tab_id);
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), IDT_PENDING_OVERLAY);
                    }
                    if let Some(ref m) = self.metrics {
                        m.record(
                            "cancel_ack",
                            Some(tab.tab_id),
                            Some(pending.generation),
                            None,
                            None,
                        );
                    }
                    self.refresh_chrome_and_overlays();
                    if pending.focus_was_in_list {
                        self.pending_sync.focus_target = Some(self.active_list_hwnd());
                    }
                    // The old list is back. Watch its folder again and make up for a refresh that
                    // the cancelled navigation replaced.
                    let unwatched = self.watched_dir.as_ref()
                        != self.active_tab().visible_location().as_fs_path();
                    self.attach_watcher_for_active_tab();
                    if self.active_tab().committed.is_some()
                        && (unwatched || self.active_tab().last_dirty)
                    {
                        self.refresh_when_due(self.active_tab);
                    }
                }
            }
            Command::RetryNav => {
                if let Some(err) = self.active_tab().error.clone() {
                    self.start_navigation(self.active_tab, err.target, None, None);
                }
            }
            Command::FocusAddress => {
                self.set_address_editing(true);
            }
            Command::FocusFilter => {
                if self.chrome.narrow_mode && !self.narrow_filter_swapped {
                    self.narrow_filter_swapped = true;
                    self.address_editing = false;
                    self.layout_children();
                }
                self.pending_sync.focus_target = Some(self.edit_filter);
            }
            Command::ClearFilter => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), IDT_FILTER_DEBOUNCE);
                }
                self.suppress_edit_change = true;
                set_window_text_str(self.edit_filter, "");
                self.suppress_edit_change = false;
                if self.narrow_filter_swapped {
                    self.narrow_filter_swapped = false;
                    self.layout_children();
                }
                self.apply_filter_text(String::new());
                self.pending_sync.focus_target = Some(self.active_list_hwnd());
            }
            Command::ToggleSearchSubfolders => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), IDT_FILTER_DEBOUNCE);
                }
                let text = get_window_text_string(self.edit_filter);
                {
                    let tab = self.active_tab_mut();
                    tab.search_subfolders = !tab.search_subfolders;
                }
                self.apply_filter_text(text);
                self.refresh_chrome_and_overlays();
            }
            Command::ToggleSearchRegex => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), IDT_FILTER_DEBOUNCE);
                }
                let text = get_window_text_string(self.edit_filter);
                {
                    let tab = self.active_tab_mut();
                    tab.search_regex = !tab.search_regex;
                }
                self.apply_filter_text(text);
                self.refresh_chrome_and_overlays();
            }
            Command::ToggleSearchEverything => {
                self.settings.search_use_everything_index =
                    !self.settings.search_use_everything_index;
                self.dirty_settings.search_use_everything_index = true;
                self.request_settings_save();
                let should_rerun = self.active_tab().search_subfolders
                    && !self.active_tab().saved_filter.trim().is_empty();
                if should_rerun {
                    let text = self.active_tab().saved_filter.clone();
                    self.apply_filter_text(text);
                } else {
                    self.refresh_chrome_only();
                }
            }
            Command::OpenFileLocation => {
                let target = {
                    let tab = self.active_tab();
                    tab.committed.as_ref().and_then(|view| {
                        let row = self
                            .listview
                            .focused_row()
                            .or_else(|| view.selected_row_indices().first().copied())?;
                        let ei = view.entry_index_at_row(row)?;
                        let parent = view.snapshot.entry_parent_dir(ei);
                        let key = EntryKey::from_slice(view.snapshot.name_slice(ei));
                        Some((parent, key))
                    })
                };
                if let Some((parent, reveal_key)) = target {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), IDT_FILTER_DEBOUNCE);
                    }
                    self.suppress_edit_change = true;
                    set_window_text_str(self.edit_filter, "");
                    self.suppress_edit_change = false;
                    let idx = self.active_tab;
                    if !self.tabs[idx].is_showing_search_results() {
                        self.read_active_list_state();
                    }
                    {
                        let tab = self.active_tab_mut();
                        tab.update_current_history_snapshot();
                        tab.search_subfolders = false;
                        tab.saved_filter.clear();
                        tab.clear_search_runtime_state();
                    }
                    self.start_navigation(
                        self.active_tab,
                        Location::FsPath(parent),
                        Some(reveal_key),
                        None,
                    );
                }
            }
            Command::OpenFilterMenu => self.prepare_filter_menu(),
            Command::OpenInEverything => self.launch_everything_current(),
            Command::ConfigureEverything => self.prepare_everything_menu(),
            Command::ToggleDrawerOrTree => {
                if self.chrome.narrow_mode {
                    self.drawer_open = !self.drawer_open;
                    self.layout_children();
                    self.pending_sync.focus_target = Some(if self.drawer_open {
                        self.treeview.hwnd
                    } else {
                        self.active_list_hwnd()
                    });
                } else {
                    self.settings.nav_pane_visible = !self.settings.nav_pane_visible;
                    self.dirty_settings.nav_pane_visible = true;
                    self.request_settings_save();
                    self.layout_children();
                    if self.settings.nav_pane_visible {
                        self.pending_sync.focus_target = Some(self.treeview.hwnd);
                    }
                }
                self.pending_sync.repaint_main = true;
            }
            Command::ToggleNavPane => {
                self.settings.nav_pane_visible = !self.settings.nav_pane_visible;
                self.dirty_settings.nav_pane_visible = true;
                self.request_settings_save();
                self.layout_children();
                self.pending_sync.repaint_main = true;
            }
            Command::ToggleHidden => {
                self.settings.show_hidden = !self.settings.show_hidden;
                self.dirty_settings.show_hidden = true;
                self.request_settings_save();
                self.apply_visibility_to_all_tabs();
            }
            Command::ToggleProtectedSystem => {
                self.settings.show_protected_system = !self.settings.show_protected_system;
                self.dirty_settings.show_protected_system = true;
                self.request_settings_save();
                self.apply_visibility_to_all_tabs();
            }
            Command::SyncTreeToFolder => {
                self.settings.sync_tree_to_folder = !self.settings.sync_tree_to_folder;
                self.dirty_settings.sync_tree_to_folder = true;
                self.request_settings_save();
                if self.settings.sync_tree_to_folder
                    && let Some(wp) = self.active_tab().visible_location().as_fs_path().cloned()
                    && let Some(hitem) = self.treeview.find_node_hitem_for_path(&wp)
                {
                    self.treeview.select_and_reveal_hitem(hitem);
                }
            }
            Command::ToggleCompactRows => {
                self.settings.compact_rows = !self.settings.compact_rows;
                self.dirty_settings.compact_rows = true;
                self.request_settings_save();
                let compact = self.settings.compact_rows;
                self.dpi = DpiMetrics::from_dpi(self.dpi.dpi, compact, false);
                self.listview
                    .rebuild_image_list(self.dpi.row_h, self.dpi.dpi);
                self.treeview.apply_theme(&self.theme, self.dpi.row_h);
                self.layout_children();
            }
            Command::SetFolderView(mode) => {
                if self.settings.view_mode != mode {
                    self.settings.view_mode = mode;
                    self.dirty_settings.view_mode = true;
                    self.request_settings_save();
                    let dpi = self.dpi.dpi;
                    self.listview.set_view_mode(mode, dpi);
                    self.layout_children();
                    self.pending_sync.repaint_lv = true;
                    if mode == FolderViewMode::Thumbnails {
                        self.request_visible_thumbnails();
                    } else if mode == FolderViewMode::Detailed {
                        self.request_visible_shell_props();
                    }
                }
            }
            Command::SortBy(col) => {
                let fs_path = self.active_tab().visible_location().as_fs_path().cloned();
                let mut applied_sort = None;
                {
                    let tab = self.active_tab_mut();
                    if let Some(ref mut view) = tab.committed {
                        view.top_anchor_key = None;
                        view.keep_focused_visible = true;
                        if view.sort.column == col {
                            view.sort.direction = view.sort.direction.flipped();
                        } else {
                            view.sort.column = col;
                            view.sort.direction = default_direction_for_column(col);
                        }
                        let sort = view.sort;
                        if sort.column != SortColumn::Folder {
                            tab.saved_sort = sort;
                        }
                        tab.view_rev += 1;
                        let rev = tab.view_rev;
                        let nav_gen = tab.nav_gen;
                        let tid = tab.tab_id;
                        let snap = Arc::clone(&view.snapshot);
                        let query = if snap.is_recursive_search() {
                            CompiledQuery::empty()
                        } else {
                            CompiledQuery::compile(&view.filter_text, tab.search_regex)
                                .unwrap_or_else(|_| CompiledQuery::empty())
                        };
                        let sh = view.show_hidden;
                        let show_protected = self.settings.show_protected_system;
                        let fsizes = self.folder_sizes.get(&tid).cloned().map(Arc::new);
                        applied_sort = Some(sort);
                        self.jobs.request_projection_with_context(
                            tid,
                            nav_gen,
                            rev,
                            snap,
                            query,
                            sh,
                            show_protected,
                            sort,
                            fsizes,
                            None,
                        );
                    }
                }
                if let Some(sort) = applied_sort {
                    self.save_chosen_sort(fs_path.as_ref(), sort);
                }
            }
            Command::OpenSortMenu => self.prepare_sort_menu(),
            Command::OpenViewMenu => self.prepare_view_menu(),
            Command::OpenMoreMenu => self.prepare_more_menu(),
            Command::OpenFocused => {
                if matches!(self.active_tab().visible_location(), Location::RecycleBin) {
                    self.open_properties();
                } else if let Some((is_dir, archive, inner)) = self.focused_archive_entry() {
                    if is_dir {
                        self.start_navigation(
                            self.active_tab,
                            Location::Archive { archive, inner },
                            None,
                            None,
                        );
                    } else {
                        let tab_id = self.active_tab().tab_id;
                        let key = archive.to_string_lossy().to_lowercase();
                        let password = self.archive_passwords.get(&key).cloned();
                        self.status_banner_notice = Some("Opening archive item…".to_string());
                        self.jobs.spawn_extract_archive_temp(
                            tab_id,
                            archive,
                            vec![inner],
                            password,
                            ArchiveTempIntent::Open,
                        );
                        self.pending_sync.repaint_main = true;
                    }
                } else if let Some((is_dir, target)) = self.focused_row_target() {
                    if is_dir {
                        self.start_navigation(
                            self.active_tab,
                            Location::FsPath(target),
                            None,
                            None,
                        );
                    } else if is_shortcut_file(&target) {
                        self.open_shortcut(target, LinkOpenIn::ThisTab);
                    } else if is_archive_path(&target).is_some() {
                        self.start_navigation(
                            self.active_tab,
                            Location::Archive {
                                archive: target,
                                inner: String::new(),
                            },
                            None,
                            None,
                        );
                    } else {
                        self.open_file_smart(&target, false);
                    }
                }
            }
            Command::OpenFocusedFolderInNewTab => {
                if let Some((true, archive, inner)) = self.focused_archive_entry() {
                    self.open_tab(Location::Archive { archive, inner }, false);
                } else if let Some((is_dir, target)) = self.focused_row_target() {
                    if is_dir {
                        self.open_tab(Location::FsPath(target), false);
                    } else if is_shortcut_file(&target) {
                        self.open_shortcut(target, LinkOpenIn::NewTab);
                    } else if is_archive_path(&target).is_some() {
                        self.open_tab(
                            Location::Archive {
                                archive: target,
                                inner: String::new(),
                            },
                            false,
                        );
                    }
                }
            }
            Command::OpenFocusedFolderInNewWindow => {
                if let Some((is_dir, target)) = self.focused_row_target() {
                    if is_dir {
                        launch_new_window_at(&Location::FsPath(target));
                    } else if is_shortcut_file(&target) {
                        self.open_shortcut(target, LinkOpenIn::NewWindow);
                    }
                }
            }
            Command::OpenInLightPad => self.open_selection_in_companion(CompanionApp::LightPad),
            Command::OpenInLightFrame => self.open_selection_in_companion(CompanionApp::LightFrame),
            Command::ConfigureLightPad => self.prepare_companion_menu(CompanionApp::LightPad),
            Command::ConfigureLightFrame => self.prepare_companion_menu(CompanionApp::LightFrame),
            Command::ConfigureDefaultExplorer => {
                self.deferred_ui = Some(DeferredUiAction::ConfigureDefaultExplorer);
            }
            Command::Properties => self.open_properties(),
            Command::CopyAsPath => self.copy_as_path_text(),
            Command::TogglePinCurrentOrFocused => self.toggle_pin(),
            Command::CycleRegion(forward) => self.cycle_focus_region(forward),
            Command::CheckForUpdates => self.trigger_update_check(true),
            Command::InstallUpdate => {
                if let Some(info) = self.available_update.clone() {
                    if !self.installing_update {
                        self.deferred_ui = Some(DeferredUiAction::ConfirmUpdate(info));
                    }
                } else {
                    self.trigger_update_check(true);
                }
            }
            Command::SetUpdateChannel(channel) => {
                if self.settings.update_channel != channel {
                    self.settings.update_channel = channel;
                    self.dirty_settings.update_channel = true;
                    self.available_update = None;
                    self.status_banner_notice =
                        Some(format!("Switched to {} update channel", channel.label()));
                    self.request_settings_save();
                    self.layout_children();
                    unsafe {
                        let _ = InvalidateRect(Some(self.hwnd), None, false);
                    }
                    self.trigger_update_check(false);
                }
            }
            Command::About => {
                let lp = if self.is_companion_available(CompanionApp::LightPad) {
                    "Detected"
                } else {
                    "Not detected"
                };
                let lf = if self.is_companion_available(CompanionApp::LightFrame) {
                    "Detected"
                } else {
                    "Not detected"
                };
                let ev = if self.is_everything_available() {
                    "Detected"
                } else {
                    "Not detected"
                };
                let body = format!(
                    "LightCommander v{} (Rust + Win32)\nFast, self-contained Windows file browser.\n\nUpdate channel: {}\nCompanion integrations:\n• LightPad: {lp}\n• LightFrame: {lf}\n• Everything: {ev}",
                    update::CURRENT_VERSION,
                    self.settings.update_channel.label()
                );
                self.deferred_ui = Some(DeferredUiAction::MessageInfoCopyable {
                    title: "About LightCommander".to_string(),
                    msg: body.clone(),
                    copy_text: body,
                });
            }
            Command::NewFolder => self.begin_inline_new_folder(),
            Command::NewTextFile => self.begin_inline_new_text_file(),
            Command::Rename => {
                if matches!(self.active_tab().visible_location(), Location::ThisPc) {
                    self.begin_inline_rename_volume();
                } else if self
                    .active_tab()
                    .committed
                    .as_ref()
                    .is_some_and(|v| v.selected_keys.len() > 1)
                {
                    self.open_multi_rename();
                } else {
                    self.begin_inline_rename();
                }
            }
            Command::MultiRename => self.open_multi_rename(),
            Command::Cut => self.perform_clipboard_copy_cut(true),
            Command::Copy => self.perform_clipboard_copy_cut(false),
            Command::Paste => self.perform_clipboard_paste(),
            Command::PasteIntoFolder => self.perform_paste_into_folder(),
            Command::PasteShortcut => self.perform_paste_shortcut(),
            Command::CreateShortcut => self.perform_create_shortcut(),
            Command::DeleteRecycle => self.perform_recycle_delete(),
            Command::DeletePermanent => self.perform_permanent_delete(),
            Command::OpenFolderPicker => {
                self.deferred_ui = Some(DeferredUiAction::ShowFolderPicker {
                    mode: PickerDialogMode::GoTo,
                    captured: None,
                });
            }
            Command::OpenCommandPalette => {
                self.deferred_ui = Some(DeferredUiAction::OpenCommandPalette);
            }
            Command::MoveSelectedTo => self.begin_picker_transfer(true),
            Command::CopySelectedTo => self.begin_picker_transfer(false),
            Command::ReopenClosedTab => self.reopen_closed_tab(),
            Command::DuplicateTab => self.duplicate_active_tab(),
            Command::TabCloseOthers => {
                let active = self.active_tab;
                self.close_other_tabs(active);
            }
            Command::TabCloseRight => {
                let active = self.active_tab;
                self.close_tabs_to_right(active);
            }
            Command::RememberFolderSort => self.remember_current_folder_sort(),
            Command::ResetFolderSort => self.reset_current_folder_sort(),
            Command::OpenTerminalHere => self.queue_open_terminal_here(),
            Command::CopyRelativePath => self.copy_relative_path_text(),
            Command::CopyNames => self.copy_names_text(),
            Command::QuickDuplicate => self.perform_quick_duplicate(),
            Command::Undo => self.perform_undo(),
            Command::Redo => self.perform_redo(),
            Command::WindowsProperties => {
                if let Some((_, p)) = self.focused_row_target() {
                    self.deferred_ui = Some(DeferredUiAction::ShowDriveProperties(p));
                } else if let Some(dir) = self.active_tab().visible_location().as_fs_path().cloned()
                {
                    self.deferred_ui = Some(DeferredUiAction::ShowDriveProperties(dir));
                }
            }
            Command::ShellMoreOptions => {
                let paths = self.current_shell_menu_paths();
                if !paths.is_empty() {
                    let mut pt = POINT::default();
                    unsafe {
                        let _ = GetCursorPos(&mut pt);
                    }
                    self.deferred_ui = Some(DeferredUiAction::OpenShellMoreOptions { paths, pt });
                }
            }
            Command::RunFile => {
                if let Some((false, p)) = self.focused_row_target() {
                    self.deferred_ui = Some(DeferredUiAction::OpenFileViaShell(p));
                }
            }
            Command::RunAsAdmin => {
                if let Some((false, p)) = self.focused_row_target() {
                    self.deferred_ui = Some(DeferredUiAction::RunAsAdmin(p));
                }
            }
            Command::DisconnectDrive => {
                if let Some((_, p)) = self.focused_row_target() {
                    self.deferred_ui = Some(DeferredUiAction::DisconnectDrive(p));
                }
            }
            Command::OpenRecycleBinProperties => {
                self.deferred_ui = Some(DeferredUiAction::ShowRecycleBinProperties);
            }
            Command::ComputeFolderSizes => self.perform_compute_folder_sizes(),
            Command::InvertSelection => self.perform_invert_selection(),
            Command::SelectByPattern => {
                if matches!(self.active_tab().visible_location(), Location::FsPath(_)) {
                    self.deferred_ui = Some(DeferredUiAction::SelectByPattern);
                }
            }
            Command::OpenWithDialog => self.queue_open_with_dialog(),
            Command::ShowInExplorer => self.queue_show_in_explorer(),
            Command::ShowLastTransferFiles => self.show_last_transfer_files(),
            Command::ScrollToTop => self.scroll_active_list_to_top(),
            Command::RestoreSelectedFromRecycle => self.perform_restore_from_recycle(false),
            Command::RestoreAllFromRecycle => self.perform_restore_from_recycle(true),
            Command::DeleteSelectedFromRecycle => self.perform_delete_from_recycle(),
            Command::EmptyRecycleBin => self.perform_empty_recycle_bin(),
            Command::ToggleQuickLook => self.toggle_quicklook(),
            Command::CompressToZip => self.perform_compress(ArchiveFormat::Zip),
            Command::CompressTo7z => self.perform_compress(ArchiveFormat::SevenZ),
            Command::ExtractHere => self.perform_extract_here(),
            Command::ExtractToSubfolder => self.perform_extract_to_subfolder(),
            Command::ExtractToFolder => self.perform_extract_to_folder(),
        }
    }

    fn request_tab_projection(&mut self, tab_idx: usize) {
        if tab_idx >= self.tabs.len() {
            return;
        }
        if tab_idx == self.active_tab {
            self.read_active_list_state();
        }
        let show_protected = self.settings.show_protected_system;
        let WindowInner {
            ref mut tabs,
            ref jobs,
            ref folder_sizes,
            ..
        } = *self;
        let tab = &mut tabs[tab_idx];
        if let Some(ref mut view) = tab.committed {
            tab.view_rev += 1;
            let rev = tab.view_rev;
            let nav_gen = tab.nav_gen;
            let tid = tab.tab_id;
            let snap = Arc::clone(&view.snapshot);
            let query = if snap.is_recursive_search() {
                CompiledQuery::empty()
            } else {
                CompiledQuery::compile(&view.filter_text, tab.search_regex)
                    .unwrap_or_else(|_| CompiledQuery::empty())
            };
            let sh = view.show_hidden;
            let sort = view.sort;
            let fsizes = folder_sizes.get(&tid).cloned().map(Arc::new);
            jobs.request_projection_with_context(
                tid,
                nav_gen,
                rev,
                snap,
                query,
                sh,
                show_protected,
                sort,
                fsizes,
                None,
            );
        }
    }

    fn apply_visibility_to_all_tabs(&mut self) {
        let sh = self.settings.show_hidden;
        let sp = self.settings.show_protected_system;
        self.treeview.set_visibility(sh, sp);
        let drives = self.drives.clone();
        if !drives.is_empty() {
            self.treeview.set_drives(&drives);
            self.request_missing_tree_icons();
        }
        let active = self.active_tab;
        let mut rerun_active_search: Option<String> = None;
        for idx in 0..self.tabs.len() {
            self.tabs[idx].saved_show_hidden = sh;
            if idx == active
                && self.tabs[idx].search_subfolders
                && !self.tabs[idx].saved_filter.trim().is_empty()
            {
                rerun_active_search = Some(self.tabs[idx].saved_filter.clone());
            } else {
                if let Some(ref mut view) = self.tabs[idx].committed {
                    view.show_hidden = sh;
                }
                if idx == active {
                    self.request_tab_projection(idx);
                } else {
                    self.tabs[idx].last_dirty = true;
                }
            }
        }
        if let Some(text) = rerun_active_search {
            self.apply_filter_text(text);
        }
        self.pending_sync.repaint_main = true;
        self.pending_sync.repaint_tv = true;
    }

    fn close_other_tabs(&mut self, keep_idx: usize) {
        if keep_idx >= self.tabs.len() || self.tabs.len() <= 1 || !self.finish_inline_edit() {
            return;
        }
        if keep_idx != self.active_tab {
            self.switch_to_tab(keep_idx);
        }
        let keep_id = self.tabs[self.active_tab].tab_id;
        let to_close: Vec<usize> = (0..self.tabs.len())
            .filter(|&i| self.tabs[i].tab_id != keep_id)
            .rev()
            .collect();
        for idx in to_close {
            self.close_tab(idx);
        }
    }

    fn close_tabs_to_right(&mut self, anchor_idx: usize) {
        if anchor_idx + 1 >= self.tabs.len() {
            return;
        }
        for idx in ((anchor_idx + 1)..self.tabs.len()).rev() {
            self.close_tab(idx);
        }
    }

    fn current_shell_menu_paths(&self) -> Vec<WidePath> {
        match self.active_tab().visible_location() {
            Location::ThisPc => {
                let paths = capture_this_pc_selection(self.active_tab());
                if !paths.is_empty() {
                    paths
                } else if let Some((_, p)) = self.focused_row_target() {
                    vec![p]
                } else {
                    Vec::new()
                }
            }
            Location::FsPath(cur_dir) => {
                if let Some(cap) = capture_selection(self.active_tab())
                    && !cap.sources.is_empty()
                {
                    cap.sources
                } else {
                    vec![cur_dir.clone()]
                }
            }
            _ => Vec::new(),
        }
    }

    fn begin_inline_new_text_file(&mut self) {
        let elig = self.active_eligibility(has_clipboard_files());
        if !elig.can_new_folder {
            return;
        }
        let Some(dir) = self
            .active_tab()
            .committed
            .as_ref()
            .and_then(|c| c.location.as_fs_path())
            .cloned()
        else {
            return;
        };
        let in_flight = self.in_flight_ops();
        if in_flight.blocks_new_item_in_dir(&dir) {
            return;
        }
        match create_new_text_file(&dir) {
            Ok(created) => {
                let stamp = capture_file_stamp(&created);
                self.undo_stack.push(UndoOp::NewFile {
                    path: created.clone(),
                    stamp,
                    contents: None,
                });
                let child_u16 = created.file_name_u16().to_vec();
                self.reveal_created_or_renamed(&dir, &child_u16, "Created text file");
                let name = String::from_utf16_lossy(&child_u16);
                let (sel_start, sel_end) = rename_stem_selection(&name, false);
                let expected_id = capture_file_identity(&created);
                let edit_w = (self.list_rect.right - self.list_rect.left - self.dpi.scale(48))
                    .clamp(self.dpi.scale(140), self.dpi.scale(320));
                let text_h = measure_font_height(self.edit_inline, self.theme.font_body)
                    .max(self.dpi.scale(14));
                let border_y = unsafe { GetSystemMetrics(SM_CYBORDER) }.max(1);
                let edit_h = text_h + 2 * border_y + 2;
                let edit_x = self.list_rect.left + self.dpi.scale(28);
                let edit_y = self.list_rect.top + self.dpi.scale(28);
                self.inline_mode = Some(InlineEditMode::Rename {
                    dir,
                    old_name_u16: child_u16,
                    is_dir: false,
                    expected_id,
                    ordered_keys: Vec::new(),
                    current_pos: 0,
                    sel_cycle: 0,
                });
                self.pending_sync.inline_show = Some((
                    RECT {
                        left: edit_x,
                        top: edit_y,
                        right: edit_x + edit_w,
                        bottom: edit_y + edit_h,
                    },
                    name,
                    sel_start,
                    sel_end,
                ));
            }
            Err(msg) => {
                self.deferred_ui = Some(DeferredUiAction::MessageError {
                    title: "New text file".to_string(),
                    msg,
                });
            }
        }
    }

    fn begin_inline_rename_volume(&mut self) {
        let Some((_, drive_root)) = self.focused_row_target() else {
            return;
        };
        let cur_label = self
            .drives
            .iter()
            .find(|d| same_drive_letter(&drive_root, &d.root))
            .map(|d| d.volume_name.clone())
            .unwrap_or_default();
        let sel_end = cur_label.encode_utf16().count();
        self.inline_mode = Some(InlineEditMode::RenameVolume { root: drive_root });
        let edit_w = self.dpi.scale(240);
        let text_h =
            measure_font_height(self.edit_inline, self.theme.font_body).max(self.dpi.scale(14));
        let border_y = unsafe { GetSystemMetrics(SM_CYBORDER) }.max(1);
        let edit_h = text_h + 2 * border_y + 2;
        let edit_x = self.list_rect.left + self.dpi.scale(28);
        let edit_y = self.list_rect.top + self.dpi.scale(28);
        self.pending_sync.inline_show = Some((
            RECT {
                left: edit_x,
                top: edit_y,
                right: edit_x + edit_w,
                bottom: edit_y + edit_h,
            },
            cur_label,
            0,
            sel_end,
        ));
    }

    fn perform_paste_into_folder(&mut self) {
        let Some((true, dest_dir)) = self.focused_row_target() else {
            return;
        };
        let in_flight = self.in_flight_ops();
        if in_flight.blocks_new_item_in_dir(&dest_dir) {
            return;
        }
        let Some(clip) = read_clipboard_files(self.hwnd) else {
            return;
        };
        if in_flight.blocks_selection(&clip.paths, clip.is_move) {
            self.status_banner_notice = Some(
                "Skipped paste: selected items are currently in use by another transfer."
                    .to_string(),
            );
            self.pending_sync.repaint_main = true;
            return;
        }
        self.dispatch_paste(clip, dest_dir);
    }

    fn dispatch_paste(&mut self, clip: ClipboardFiles, dest: WidePath) {
        let cut = PastedCut {
            source: clip.data_object,
            clipboard: clip.cut,
        };
        self.dispatch_checked_transfer(clip.paths, dest, clip.is_move, Some(cut), None);
    }

    fn perform_paste_shortcut(&mut self) {
        let Some(dest_dir) = self
            .active_tab()
            .committed
            .as_ref()
            .and_then(|c| c.location.as_fs_path())
            .cloned()
        else {
            return;
        };
        let Some(clip) = read_clipboard_files(self.hwnd) else {
            return;
        };
        self.perform_link_drop(&clip.paths, &dest_dir);
    }

    fn perform_create_shortcut(&mut self) {
        let Some(dest_dir) = self
            .active_tab()
            .committed
            .as_ref()
            .and_then(|c| c.location.as_fs_path())
            .cloned()
        else {
            return;
        };
        let Some((_, target)) = self.focused_row_target() else {
            return;
        };
        match create_shortcut_lnk(&target, &dest_dir) {
            Ok(created) => {
                let stamp = capture_file_stamp(&created);
                let contents = read_bounded_file_bytes(&created, MAX_UNDO_FILE_CONTENT_BYTES);
                self.undo_stack.push(UndoOp::NewFile {
                    path: created.clone(),
                    stamp,
                    contents,
                });
                self.reveal_created_or_renamed(
                    &dest_dir,
                    created.file_name_u16(),
                    "Created shortcut",
                );
            }
            Err(msg) => {
                self.deferred_ui = Some(DeferredUiAction::MessageError {
                    title: "Create shortcut".to_string(),
                    msg,
                });
            }
        }
    }

    fn perform_link_drop(&mut self, sources: &[WidePath], dest_dir: &WidePath) {
        match execute_link_drop(sources, dest_dir) {
            Ok(created) => {
                if let Some(first) = created.first() {
                    self.reveal_created_or_renamed(
                        dest_dir,
                        first.file_name_u16(),
                        &format!(
                            "Created {} shortcut{}",
                            created.len(),
                            if created.len() == 1 { "" } else { "s" }
                        ),
                    );
                }
            }
            Err(msg) => {
                self.deferred_ui = Some(DeferredUiAction::MessageError {
                    title: "Create shortcut".to_string(),
                    msg,
                });
            }
        }
    }

    fn perform_quick_duplicate(&mut self) {
        let Some(dest_dir) = self
            .active_tab()
            .committed
            .as_ref()
            .and_then(|c| c.location.as_fs_path())
            .cloned()
        else {
            return;
        };
        let in_flight = self.in_flight_ops();
        if in_flight.blocks_new_item_in_dir(&dest_dir) {
            return;
        }
        let Some(cap) = capture_conflict_free_selection(self.active_tab(), &in_flight, false)
        else {
            return;
        };
        self.dispatch_transfer(cap.sources, dest_dir, false, None);
    }

    fn open_multi_rename(&mut self) {
        let in_flight = self.in_flight_ops();
        let Some(cap) = capture_conflict_free_selection(self.active_tab(), &in_flight, true) else {
            return;
        };
        if cap.sources.len() < 2 {
            return;
        }
        let Some(view) = self.active_tab().committed.as_ref() else {
            return;
        };
        let Location::FsPath(ref dir) = view.location else {
            return;
        };
        if view.snapshot.is_recursive_search() {
            self.deferred_ui = Some(DeferredUiAction::MessageInfo {
                title: "Multi-Rename".to_string(),
                msg: "Multi-Rename is available within a single folder (not across recursive search results)."
                    .to_string(),
            });
            return;
        }
        let rows = view.selected_row_indices();
        if rows.len() < 2 {
            self.begin_inline_rename();
            return;
        }
        let items: Vec<MultiRenameItem> = rows
            .into_iter()
            .filter_map(|r| view.entry_index_at_row(r))
            .map(|ei| MultiRenameItem {
                name: String::from_utf16_lossy(view.snapshot.name_slice(ei)),
                is_dir: view.snapshot.entries[ei].is_dir(),
            })
            .collect();
        let existing_names: Vec<String> = (0..view.snapshot.entries.len())
            .map(|ei| String::from_utf16_lossy(view.snapshot.name_slice(ei)))
            .collect();
        self.deferred_ui = Some(DeferredUiAction::MultiRename {
            dir: dir.clone(),
            items,
            existing_names,
        });
    }

    /// Whether a queued Undo or Redo is not finished. The next step waits for it, because the
    /// history is only up to date after that.
    fn is_history_step_pending(&self) -> bool {
        self.pending_op_meta
            .values()
            .any(|m| m.undo_transition.is_some())
    }

    /// Hand an Undo or Redo step to the file worker. `handle_ops_done` updates the history.
    fn queue_history_step(
        &mut self,
        transition: PendingUndoTransition,
        sources: Vec<WidePath>,
        submit: impl FnOnce(&OpsStaHost, Vec<WidePath>, HWND) -> windows::core::Result<u64>,
    ) -> Result<(), UndoRefusal> {
        let ops = self.ensure_ops_sta();
        let kept_selection = self.keep_selection();
        let op_id = submit(&ops, sources.clone(), self.hwnd)
            .map_err(|e| UndoRefusal::temporary(e.message()))?;
        self.pending_op_meta.insert(
            op_id,
            PendingOpMeta {
                sources,
                dest: None,
                suppress_undo: true,
                undo_transition: Some(transition),
                kept_selection: Some(kept_selection),
            },
        );
        if let Some(ref tw) = self.transfer_win {
            tw.set_queued_count(ops.queued_count());
        }
        unsafe {
            SetTimer(Some(self.hwnd), IDT_TRANSFER_SHOW, 180, None);
        }
        Ok(())
    }

    fn keep_selection(&mut self) -> KeptSelection {
        self.read_active_list_state();
        let tab = self.active_tab();
        let view = tab.committed.as_ref();
        KeptSelection {
            tab_id: tab.tab_id,
            location: tab.visible_location().clone(),
            selected: view.map(|v| v.selected_keys.clone()).unwrap_or_default(),
            focused: view.and_then(|v| v.focused_key.clone()),
        }
    }

    /// Keep items selected that got other names in the folder shown. If nothing was selected,
    /// select those that came back to it. `moved` has the old and the new path of each item.
    fn reselect_moved(&mut self, kept: KeptSelection, moved: &[(WidePath, WidePath)]) {
        self.read_active_list_state();
        let tab = self.active_tab();
        if tab.tab_id != kept.tab_id
            || *tab.visible_location() != kept.location
            || tab.pending.is_some()
            || tab.is_showing_search_results()
            || tab.search_in_progress
        {
            return;
        }
        let Some(view) = tab.committed.as_ref() else {
            return;
        };
        let Location::FsPath(ref dir) = view.location else {
            return;
        };
        let is_here = |path: &WidePath| {
            path.parent()
                .is_some_and(|p| eq_ignore_ascii_case_u16(p.as_slice(), dir.as_slice()))
        };
        let key = |path: &WidePath| EntryKey::from_slice(path.file_name_u16());
        let mut renamed = HashMap::new();
        let mut came_back = HashSet::new();
        // The items are moved back in reverse order.
        let mut first_back = None;
        for (from, to) in moved.iter().filter(|(_, to)| is_here(to)) {
            if is_here(from) {
                renamed.insert(key(from), key(to));
            } else {
                came_back.insert(key(to));
                first_back = Some(key(to));
            }
        }
        if renamed.is_empty() && !kept.selected.is_empty() {
            return;
        }
        let now = |k: &EntryKey| renamed.get(k).unwrap_or(k).clone();
        // A refresh drops the old names from the selection. With any other difference the user has
        // changed it in the meantime, and then nothing is selected that is not selected now.
        let current = &view.selected_keys;
        let mut without_renamed = kept.selected.clone();
        without_renamed.retain(|k| !renamed.contains_key(k));
        let is_unchanged = *current == kept.selected || *current == without_renamed;
        let (selected, focused): (HashSet<EntryKey>, _) = if !is_unchanged {
            let focused = view.focused_key.as_ref().or(current.iter().next());
            (current.iter().map(now).collect(), focused.map(now))
        } else if kept.selected.is_empty() {
            (came_back, first_back)
        } else {
            let focused = kept.focused.as_ref().map_or(first_back, |k| Some(now(k)));
            (kept.selected.iter().map(now).collect(), focused)
        };
        let Some(focused) = focused.filter(|_| selected != view.selected_keys) else {
            return;
        };
        let mut refresh = reveal_refresh_state(tab, focused);
        refresh.selected_keys = selected;
        self.start_reveal_refresh(refresh, false);
    }

    /// Show what an Undo or Redo step did and update the history, unless it was queued.
    fn finish_history_step(
        &mut self,
        transition: PendingUndoTransition,
        result: Result<String, UndoRefusal>,
        queued: bool,
    ) {
        let title = match transition {
            PendingUndoTransition::Undo(_) => "Undo",
            PendingUndoTransition::Redo(_) => "Redo",
        };
        let msg = match result {
            Ok(notice) => {
                self.status_banner_notice = Some(notice);
                self.pending_sync.repaint_main = true;
                if !queued {
                    let renamed = match &transition {
                        PendingUndoTransition::Undo(op) => op.renamed_paths().map(|(a, b)| (b, a)),
                        PendingUndoTransition::Redo(op) => op.renamed_paths(),
                    };
                    self.undo_stack.apply_queued_outcome(transition, true, &[]);
                    let kept = self.keep_selection();
                    let active = self.active_tab;
                    self.start_in_place_refresh(active, true);
                    if let Some(renamed) = renamed {
                        self.reselect_moved(kept, &[renamed]);
                    }
                }
                None
            }
            Err(refusal) => Some(self.undo_stack.refuse(transition, refusal)),
        };
        if let Some(msg) = msg {
            self.deferred_ui = Some(DeferredUiAction::MessageError {
                title: title.to_string(),
                msg,
            });
        }
    }

    /// Keep an Undo or Redo step in the history, with a notice, while another operation could get
    /// in its way: one that has not reported back, or one that runs or waits for the same files.
    fn must_history_step_wait(&mut self, step: Option<&UndoOp>) -> bool {
        let Some(step) = step else {
            return true;
        };
        let in_flight = self.in_flight_ops();
        let bin_items: Vec<WidePath> = match step {
            UndoOp::Recycle { pairs, .. } => pairs.iter().map(|(_, bin)| bin.clone()).collect(),
            _ => Vec::new(),
        };
        let notice = if self.is_history_step_pending() {
            "Wait for the current undo or redo to finish."
        } else if in_flight.blocks_selection(&step.paths(), true)
            || in_flight.blocks_recycle_items(&bin_items)
        {
            "Cannot undo or redo while a file operation uses the same files. Try again when it is \
             finished."
        } else if self.ops_sta.as_ref().is_some_and(|o| o.has_results()) {
            // It may have been a merge, after which older steps are not safe.
            "Wait for the current file operation to finish."
        } else {
            return false;
        };
        self.status_banner_notice = Some(notice.to_string());
        self.pending_sync.repaint_main = true;
        true
    }

    fn perform_undo(&mut self) {
        let step = self.undo_stack.peek_undo().cloned();
        if self.must_history_step_wait(step.as_ref()) {
            return;
        }
        let Some(mut op) = self.undo_stack.pop_undo() else {
            return;
        };
        let mut queued = false;
        let result: Result<String, UndoRefusal> = match &mut op {
            UndoOp::Rename {
                dir,
                old_name,
                new_name,
                identity,
            } => {
                let cur_u16: Vec<u16> = new_name.encode_utf16().collect();
                verify_undo_identity(&dir.join_child(&cur_u16), *identity)
                    .and_then(|()| {
                        rename_item_safe(dir, &cur_u16, old_name, *identity)
                            .map_err(UndoRefusal::temporary)
                    })
                    .map(|_| format!("Undid rename: '{old_name}'"))
            }
            UndoOp::BatchRename {
                dir,
                items,
                identities,
            } => {
                queued = true;
                let path = |name: &str| dir.join_child(&name.encode_utf16().collect::<Vec<u16>>());
                let (targets, sources) = items
                    .iter()
                    .rev()
                    .map(|(old_name, new_name)| (path(old_name), path(new_name)))
                    .unzip();
                let mut ids = identities.clone();
                ids.resize(items.len(), None);
                ids.reverse();
                let count = items.len();
                self.queue_history_step(
                    PendingUndoTransition::Undo(op.clone()),
                    sources,
                    |ops, sources, hwnd| {
                        ops.submit_rename(sources, targets, Some(ids), StepCheck::History, hwnd)
                    },
                )
                .map(|()| format!("Renaming {count} item(s) back…"))
            }
            UndoOp::Move { items, identities } => {
                queued = true;
                // Last moved, first back: an item may have been moved out of a folder that was
                // moved after it.
                let (targets, sources) = items.iter().rev().cloned().unzip();
                let mut ids = identities.clone();
                ids.resize(items.len(), None);
                ids.reverse();
                let count = items.len();
                self.queue_history_step(
                    PendingUndoTransition::Undo(op.clone()),
                    sources,
                    |ops, sources, hwnd| ops.submit_exact_moves(sources, targets, ids, hwnd),
                )
                .map(|()| format!("Moving {count} item(s) back…"))
            }
            UndoOp::NewFolder { path, identity } => {
                queued = true;
                let (path, identity) = (path.clone(), *identity);
                self.queue_history_step(
                    PendingUndoTransition::Undo(op.clone()),
                    vec![path.clone()],
                    |ops, sources, hwnd| {
                        let verb = WriteVerb::RemoveFolder;
                        ops.submit_undo_creation(verb, sources, identity, StepCheck::None, hwnd)
                    },
                )
                .map(|()| format!("Removing '{}'…", path.display_name()))
            }
            UndoOp::NewFile {
                path,
                stamp,
                contents,
            } => {
                // If the file is edited before the worker checks it, the step is refused, and these
                // contents are not used.
                if contents.is_none() && stamp.is_some_and(|s| s.size > 0) {
                    *contents = read_bounded_file_bytes(path, MAX_UNDO_FILE_CONTENT_BYTES);
                }
                queued = true;
                let path = path.clone();
                let check = StepCheck::NewFile(*stamp);
                self.queue_history_step(
                    PendingUndoTransition::Undo(op.clone()),
                    vec![path.clone()],
                    |ops, sources, hwnd| {
                        ops.submit_undo_creation(WriteVerb::Recycle, sources, None, check, hwnd)
                    },
                )
                .map(|()| format!("Removing '{}'…", path.display_name()))
            }
            UndoOp::Recycle { pairs, .. } => {
                queued = true;
                let targets: Vec<WidePath> = pairs
                    .iter()
                    .map(|(orig, rec)| if rec.as_slice().is_empty() { orig } else { rec })
                    .cloned()
                    .collect();
                let count = pairs.len();
                self.queue_history_step(
                    PendingUndoTransition::Undo(op.clone()),
                    targets,
                    |ops, sources, hwnd| {
                        ops.submit(WriteVerb::RestoreRecycle, sources, None, false, hwnd)
                    },
                )
                .map(|()| format!("Restoring {count} item(s) from Recycle Bin…"))
            }
        };
        self.finish_history_step(PendingUndoTransition::Undo(op), result, queued);
    }

    fn perform_redo(&mut self) {
        let step = self.undo_stack.peek_redo().cloned();
        if self.must_history_step_wait(step.as_ref()) {
            return;
        }
        let Some(mut op) = self.undo_stack.pop_redo() else {
            return;
        };
        let mut queued = false;
        let result: Result<String, UndoRefusal> = match &mut op {
            UndoOp::Rename {
                dir,
                old_name,
                new_name,
                identity,
            } => {
                let old_u16: Vec<u16> = old_name.encode_utf16().collect();
                verify_undo_identity(&dir.join_child(&old_u16), *identity)
                    .and_then(|()| {
                        rename_item_safe(dir, &old_u16, new_name, *identity)
                            .map_err(UndoRefusal::temporary)
                    })
                    .map(|_| format!("Redid rename: '{new_name}'"))
            }
            UndoOp::BatchRename {
                dir,
                items,
                identities,
            } => {
                queued = true;
                let path = |name: &str| dir.join_child(&name.encode_utf16().collect::<Vec<u16>>());
                let (sources, targets) = items
                    .iter()
                    .map(|(old_name, new_name)| (path(old_name), path(new_name)))
                    .unzip();
                let mut ids = identities.clone();
                ids.resize(items.len(), None);
                let count = items.len();
                self.queue_history_step(
                    PendingUndoTransition::Redo(op.clone()),
                    sources,
                    |ops, sources, hwnd| {
                        ops.submit_rename(sources, targets, Some(ids), StepCheck::History, hwnd)
                    },
                )
                .map(|()| format!("Renaming {count} item(s) again…"))
            }
            UndoOp::Move { items, identities } => {
                queued = true;
                let (sources, targets) = items.iter().cloned().unzip();
                let mut ids = identities.clone();
                ids.resize(items.len(), None);
                let count = items.len();
                self.queue_history_step(
                    PendingUndoTransition::Redo(op.clone()),
                    sources,
                    |ops, sources, hwnd| ops.submit_exact_moves(sources, targets, ids, hwnd),
                )
                .map(|()| format!("Moving {count} item(s) again…"))
            }
            UndoOp::NewFolder { path, identity } => {
                if let Some(parent) = path.parent() {
                    let name = String::from_utf16_lossy(path.file_name_u16());
                    create_new_folder(&parent, &name)
                        .map(|created| {
                            *identity = capture_file_identity(&created);
                            format!("Recreated folder '{name}'")
                        })
                        .map_err(UndoRefusal::temporary)
                } else {
                    Err(UndoRefusal::permanent(
                        "Cannot recreate folder without parent.".to_string(),
                    ))
                }
            }
            UndoOp::NewFile {
                path,
                stamp,
                contents,
            } => write_new_file_exclusive(path, contents.as_deref())
                .map(|new_stamp| {
                    *stamp = new_stamp;
                    format!("Recreated file '{}'", path.display_name())
                })
                .map_err(UndoRefusal::temporary),
            UndoOp::Recycle { pairs, identities } => {
                queued = true;
                let originals: Vec<WidePath> = pairs.iter().map(|(orig, _)| orig.clone()).collect();
                let count = originals.len();
                let mut ids = identities.clone();
                ids.resize(count, None);
                self.queue_history_step(
                    PendingUndoTransition::Redo(op.clone()),
                    originals,
                    |ops, sources, hwnd| ops.submit_redo_recycle(sources, ids, hwnd),
                )
                .map(|()| format!("Deleting {count} item(s) again…"))
            }
        };
        self.finish_history_step(PendingUndoTransition::Redo(op), result, queued);
    }

    fn perform_compute_folder_sizes(&mut self) {
        let (tab_id, nav_gen, dir, folder_names) = {
            let tab = self.active_tab();
            let Some(view) = tab.committed.as_ref() else {
                return;
            };
            let Location::FsPath(ref cur_dir) = view.location else {
                return;
            };
            if view.snapshot.is_recursive_search() {
                return;
            }
            let mut dirs = Vec::new();
            for &ei_u32 in &view.ordered_indices {
                let ei = ei_u32 as usize;
                let rec = &view.snapshot.entries[ei];
                if rec.is_dir() && !rec.is_symlink_or_junction() {
                    dirs.push(view.snapshot.name_slice(ei).to_vec());
                }
            }
            (tab.tab_id, tab.nav_gen, cur_dir.clone(), dirs)
        };
        if folder_names.is_empty() {
            return;
        }
        self.status_banner_notice = Some(format!(
            "Calculating sizes for {} folder{}…",
            folder_names.len(),
            if folder_names.len() == 1 { "" } else { "s" }
        ));
        self.jobs
            .request_folder_sizes(tab_id, nav_gen, dir, folder_names);
        self.pending_sync.repaint_main = true;
    }

    fn perform_invert_selection(&mut self) {
        self.read_active_list_state();
        let idx = self.active_tab;
        if let Some(ref mut view) = self.tabs[idx].committed {
            let mut next = HashSet::with_capacity(view.ordered_indices.len());
            for &ei in &view.ordered_indices {
                let key = view.snapshot.entry_key(ei as usize);
                if !view.selected_keys.contains(&key) {
                    next.insert(key);
                }
            }
            view.selected_keys = next;
            self.sync_active_selection_only();
            self.refresh_chrome_only();
        }
    }

    fn apply_select_by_pattern(&mut self, pattern: &str) {
        let Ok(query) = CompiledQuery::compile(pattern, false) else {
            return;
        };
        if query.is_empty() {
            return;
        }
        self.read_active_list_state();
        let idx = self.active_tab;
        if let Some(ref mut view) = self.tabs[idx].committed {
            let mut matched = 0usize;
            for &ei_u32 in &view.ordered_indices {
                let ei = ei_u32 as usize;
                let rec = &view.snapshot.entries[ei];
                let name = view.snapshot.name_slice(ei);
                if query.matches_entry(name, rec.is_dir(), rec.size) {
                    view.selected_keys.insert(view.snapshot.entry_key(ei));
                    matched += 1;
                }
            }
            self.sync_active_selection_only();
            self.status_banner_notice = Some(format!("Selected {matched} matching item(s)."));
            self.refresh_chrome_only();
            self.pending_sync.repaint_main = true;
        }
    }

    fn handle_drop_payload(&mut self, payload: DropPayload) -> bool {
        if payload.sources.is_empty() {
            return false;
        }
        if payload.is_right_drag {
            let pt = payload.screen_pt;
            let items = vec![
                PopupMenuItem::new(IDM_DRAG_COPY, "Copy here")
                    .glyph(0xE8C8)
                    .default_action(payload.action == DropAction::Copy)
                    .into(),
                PopupMenuItem::new(IDM_DRAG_MOVE, "Move here")
                    .glyph(0xE8DE)
                    .default_action(payload.action == DropAction::Move)
                    .into(),
                PopupMenuItem::new(IDM_DRAG_LINK, "Create shortcuts here")
                    .glyph(0xE71B)
                    .default_action(payload.action == DropAction::Link)
                    .into(),
            ];
            self.deferred_ui = Some(DeferredUiAction::PopupMenu {
                items,
                pt,
                kind: PopupKind::RightDrag(payload),
                pin_path: None,
            });
            return true;
        }
        match payload.action {
            DropAction::Link => {
                self.perform_link_drop(&payload.sources, &payload.dest);
                true
            }
            DropAction::Move => {
                self.dispatch_transfer(payload.sources, payload.dest, true, payload.data_object)
            }
            DropAction::Copy => {
                self.dispatch_transfer(payload.sources, payload.dest, false, payload.data_object)
            }
        }
    }

    fn cancel_pending_click_rename(&mut self) {
        if self.pending_click_rename.take().is_some() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), IDT_CLICK_RENAME);
            }
        }
    }

    fn begin_inline_new_folder(&mut self) {
        let elig = self.active_eligibility(has_clipboard_files());
        if !elig.can_new_folder {
            return;
        }
        let Some(dir) = self
            .active_tab()
            .committed
            .as_ref()
            .and_then(|c| c.location.as_fs_path())
            .cloned()
        else {
            return;
        };
        let suggested = suggest_unique_folder_name(&dir);
        let sel_end = suggested.encode_utf16().count();
        self.inline_mode = Some(InlineEditMode::NewFolder { dir });
        let edit_w = (self.list_rect.right - self.list_rect.left - self.dpi.scale(48))
            .clamp(self.dpi.scale(140), self.dpi.scale(320));
        let text_h =
            measure_font_height(self.edit_inline, self.theme.font_body).max(self.dpi.scale(14));
        let border_y = unsafe { GetSystemMetrics(SM_CYBORDER) }.max(1);
        let edit_h = text_h + 2 * border_y + 2;
        let edit_x = self.list_rect.left + self.dpi.scale(28);
        let edit_y = self.list_rect.top + self.dpi.scale(28);
        self.pending_sync.inline_show = Some((
            RECT {
                left: edit_x,
                top: edit_y,
                right: edit_x + edit_w,
                bottom: edit_y + edit_h,
            },
            suggested,
            0,
            sel_end,
        ));
    }

    fn begin_inline_rename(&mut self) {
        let elig = self.active_eligibility(has_clipboard_files());
        if !elig.can_rename {
            return;
        }
        let row_idx = {
            let Some(view) = self.active_tab().committed.as_ref() else {
                return;
            };
            if !matches!(view.location, Location::FsPath(_)) || view.ordered_indices.is_empty() {
                return;
            }
            let row = if let Some(r) = self.listview.focused_row() {
                r
            } else if let Some(r) = view.selected_row_indices().first().copied() {
                r
            } else {
                return;
            };
            if row >= view.ordered_indices.len() {
                return;
            }
            row
        };
        // Avoid allocating an O(N) Vec<EntryKey> on single-item F2; Tab-advance resolves rows
        // directly from `view.ordered_indices` in O(1).
        self.begin_inline_rename_row(row_idx, Vec::new(), row_idx);
    }

    fn begin_inline_rename_row(
        &mut self,
        row_idx: usize,
        ordered_keys: Vec<EntryKey>,
        current_pos: usize,
    ) {
        let (dir, old_name_u16, is_dir) = {
            let Some(view) = self.active_tab().committed.as_ref() else {
                return;
            };
            if !matches!(view.location, Location::FsPath(_)) {
                return;
            }
            let Some(ei) = view.entry_index_at_row(row_idx) else {
                return;
            };
            (
                view.snapshot.entry_parent_dir(ei),
                view.snapshot.name_slice(ei).to_vec(),
                view.snapshot.entries[ei].is_dir(),
            )
        };

        let old_path = dir.join_child(&old_name_u16);
        if self.in_flight_ops().blocks_rename(&old_path, None) {
            self.status_banner_notice = Some(
                "Cannot rename while this item or folder is in use by a transfer.".to_string(),
            );
            self.pending_sync.repaint_main = true;
            return;
        }
        let expected_id = capture_file_identity(&old_path);
        let old_str = String::from_utf16_lossy(&old_name_u16);
        let (sel_start, sel_end) = rename_stem_selection(&old_str, is_dir);

        unsafe {
            let _ = SendMessageW(
                self.listview.hwnd,
                LVM_ENSUREVISIBLE,
                Some(WPARAM(row_idx)),
                Some(LPARAM(0)),
            );
        }

        // Compute cell rect via LVM_GETSUBITEMRECT in Details mode, or LVIR_LABEL item rect otherwise.
        let (got_rect, cell_rc, header_h) = if self.settings.view_mode == FolderViewMode::Detailed {
            let mut rc = RECT {
                top: 0,
                left: LVIR_LABEL as i32,
                ..Default::default()
            };
            let ok = unsafe {
                SendMessageW(
                    self.listview.hwnd,
                    LVM_GETSUBITEMRECT,
                    Some(WPARAM(row_idx)),
                    Some(LPARAM(&mut rc as *mut _ as isize)),
                )
                .0 != 0
            };
            let hdr_raw = unsafe { SendMessageW(self.listview.hwnd, LVM_GETHEADER, None, None).0 };
            let hdr_h = if hdr_raw != 0 {
                let mut hdr_rc = RECT::default();
                if unsafe { GetWindowRect(HWND(hdr_raw as *mut _), &mut hdr_rc) }.is_ok() {
                    (hdr_rc.bottom - hdr_rc.top).max(0)
                } else {
                    0
                }
            } else {
                0
            };
            (ok, rc, hdr_h)
        } else if let Some(rc) = self.listview.label_rect(row_idx) {
            (true, rc, 0)
        } else {
            (false, RECT::default(), 0)
        };
        let text_h =
            measure_font_height(self.edit_inline, self.theme.font_body).max(self.dpi.scale(14));
        let border_y = unsafe { GetSystemMetrics(SM_CYBORDER) }.max(1);
        let edit_rect = if got_rect {
            compute_inline_rename_rect(
                self.list_rect,
                cell_rc,
                text_h,
                border_y,
                header_h,
                self.settings.view_mode,
                &self.dpi,
            )
        } else {
            let edit_h = text_h + 2 * border_y + 2;
            let ex = self.list_rect.left + self.dpi.scale(28);
            let ey = self.list_rect.top + self.dpi.scale(28);
            RECT {
                left: ex,
                top: ey,
                right: ex + self.dpi.scale(240),
                bottom: ey + edit_h,
            }
        };

        self.inline_mode = Some(InlineEditMode::Rename {
            dir,
            old_name_u16,
            is_dir,
            expected_id,
            ordered_keys,
            current_pos,
            sel_cycle: 0,
        });
        self.pending_sync.inline_show = Some((edit_rect, old_str, sel_start, sel_end));
    }

    /// Commit a name being edited before something else takes over the list or the focus, as the
    /// editor does when it loses the focus. Returns `false` if the name cannot be used or needs an
    /// answer first: the editor then stays open and the caller must not go on.
    fn finish_inline_edit(&mut self) -> bool {
        if self.inline_mode.is_some() {
            self.commit_inline_edit_inner();
        }
        self.inline_mode.is_none()
    }

    fn commit_inline_edit_inner(&mut self) {
        let Some(mode) = self.inline_mode.clone() else {
            return;
        };
        let new_name = get_window_text_string(self.edit_inline);
        let trimmed = new_name.trim_matches(['\r', '\n']);

        match mode {
            InlineEditMode::NewFolder { dir } => {
                let proposed_u16: Vec<u16> = trimmed.encode_utf16().collect();
                let proposed = dir.join_child(&proposed_u16);
                let in_flight = self.in_flight_ops();
                if in_flight.blocks_new_item_in_dir(&dir)
                    || in_flight.conflicts_with_proposed_child(&proposed)
                {
                    self.deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "New folder".to_string(),
                        msg: format!(
                            "Cannot create '{trimmed}' because that path conflicts with an active transfer."
                        ),
                    });
                    return;
                }
                match create_new_folder(&dir, trimmed) {
                    Ok(created) => {
                        self.inline_mode = None;
                        self.pending_sync.inline_hide = true;
                        self.undo_stack.push(UndoOp::NewFolder {
                            path: created.clone(),
                            identity: capture_file_identity(&created),
                        });
                        self.reveal_created_or_renamed(
                            &dir,
                            created.file_name_u16(),
                            "Created folder",
                        );
                    }
                    Err(msg) => {
                        self.deferred_ui = Some(DeferredUiAction::MessageError {
                            title: "New folder".to_string(),
                            msg,
                        });
                    }
                }
            }
            InlineEditMode::RenameVolume { root } => match set_drive_volume_label(&root, trimmed) {
                Ok(()) => {
                    self.inline_mode = None;
                    self.pending_sync.inline_hide = true;
                    self.pending_sync.focus_target = Some(self.active_list_hwnd());
                    self.status_banner_notice = Some("Updated volume label.".to_string());
                    self.maybe_refresh_drives(true);
                    self.pending_sync.repaint_main = true;
                }
                Err(msg) => {
                    self.inline_mode = None;
                    self.pending_sync.inline_hide = true;
                    self.deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Rename drive".to_string(),
                        msg,
                    });
                }
            },
            InlineEditMode::Rename {
                dir,
                old_name_u16,
                is_dir,
                expected_id,
                ..
            } => {
                if let Err(err) = validate_entry_name(trimmed) {
                    self.deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Rename".to_string(),
                        msg: err.to_string(),
                    });
                    return;
                }
                let old_str = String::from_utf16_lossy(&old_name_u16);
                if old_str == trimmed {
                    self.inline_mode = None;
                    self.pending_sync.inline_hide = true;
                    self.pending_sync.focus_target = Some(self.listview.hwnd);
                    let idx = self.active_tab;
                    if self.tabs[idx].needs_reconcile {
                        self.tabs[idx].needs_reconcile = false;
                        self.start_in_place_refresh(idx, true);
                    }
                    return;
                }
                if extension_changed(&old_str, trimmed, is_dir) {
                    self.deferred_ui = Some(DeferredUiAction::ConfirmExtRename {
                        dir,
                        old_name_u16,
                        new_name: trimmed.to_string(),
                        expected_id,
                    });
                    return;
                }
                self.finish_rename(&dir, &old_name_u16, trimmed, expected_id);
            }
        }
    }

    fn commit_inline_rename_and_advance_inner(&mut self, forward: bool) {
        let Some(mode) = self.inline_mode.clone() else {
            return;
        };
        let InlineEditMode::Rename {
            dir,
            old_name_u16,
            is_dir,
            expected_id,
            mut ordered_keys,
            current_pos,
            ..
        } = mode
        else {
            self.commit_inline_edit_inner();
            return;
        };
        let new_name = get_window_text_string(self.edit_inline);
        let trimmed = new_name.trim_matches(['\r', '\n']);
        if let Err(err) = validate_entry_name(trimmed) {
            self.deferred_ui = Some(DeferredUiAction::MessageError {
                title: "Rename".to_string(),
                msg: err.to_string(),
            });
            return;
        }
        let old_str = String::from_utf16_lossy(&old_name_u16);
        let renamed_child_u16 = if old_str == trimmed {
            None
        } else if extension_changed(&old_str, trimmed, is_dir) {
            self.deferred_ui = Some(DeferredUiAction::ConfirmExtRename {
                dir,
                old_name_u16,
                new_name: trimmed.to_string(),
                expected_id,
            });
            return;
        } else {
            let old_path = dir.join_child(&old_name_u16);
            let new_u16: Vec<u16> = trimmed.encode_utf16().collect();
            let new_path = dir.join_child(&new_u16);
            if self
                .in_flight_ops()
                .blocks_rename(&old_path, Some(&new_path))
            {
                self.deferred_ui = Some(DeferredUiAction::MessageError {
                    title: "Rename".to_string(),
                    msg: "Cannot rename because the source or target conflicts with an active transfer."
                        .to_string(),
                });
                return;
            }
            match rename_item_safe(&dir, &old_name_u16, trimmed, expected_id) {
                Ok(renamed) => {
                    let new_u16 = renamed.file_name_u16().to_vec();
                    if new_u16 != old_name_u16 {
                        self.undo_stack.push(UndoOp::Rename {
                            dir: dir.clone(),
                            old_name: old_str,
                            new_name: String::from_utf16_lossy(&new_u16),
                            identity: capture_file_identity(&renamed),
                        });
                    }
                    if current_pos < ordered_keys.len() {
                        let old_key = ordered_keys[current_pos].as_slice();
                        let slash = b'\\' as u16;
                        ordered_keys[current_pos] =
                            if let Some(pos) = old_key.iter().rposition(|&c| c == slash) {
                                let mut full_key = Vec::with_capacity(pos + 1 + new_u16.len());
                                full_key.extend_from_slice(&old_key[..=pos]);
                                full_key.extend_from_slice(&new_u16);
                                EntryKey(full_key.into_boxed_slice())
                            } else {
                                EntryKey::from_slice(&new_u16)
                            };
                    }
                    self.tabs[self.active_tab].needs_reconcile = true;
                    Some(new_u16)
                }
                Err(msg) => {
                    self.deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Rename".to_string(),
                        msg,
                    });
                    return;
                }
            }
        };

        if ordered_keys.len() <= 1 {
            self.inline_mode = None;
            self.pending_sync.inline_hide = true;
            if let Some(child_u16) = renamed_child_u16 {
                self.reveal_created_or_renamed(&dir, &child_u16, "Renamed item");
            } else {
                self.pending_sync.focus_target = Some(self.listview.hwnd);
                let idx = self.active_tab;
                if self.tabs[idx].needs_reconcile {
                    self.tabs[idx].needs_reconcile = false;
                    self.start_in_place_refresh(idx, true);
                }
            }
            return;
        }

        let (next_pos, target_row) = if ordered_keys.is_empty() {
            let total = self
                .active_tab()
                .committed
                .as_ref()
                .map(|v| v.ordered_indices.len())
                .unwrap_or(0);
            if total == 0 {
                (0, None)
            } else {
                let np = if forward {
                    (current_pos + 1) % total
                } else if current_pos == 0 || current_pos >= total {
                    total - 1
                } else {
                    current_pos - 1
                };
                let key = self
                    .active_tab()
                    .committed
                    .as_ref()
                    .and_then(|v| v.entry_index_at_row(np).map(|ei| v.snapshot.entry_key(ei)));
                (np, key.map(|k| (np, k)))
            }
        } else {
            let len = ordered_keys.len();
            let mut np = current_pos;
            let mut found: Option<(usize, EntryKey)> = None;
            for _ in 0..len {
                np = if forward {
                    (np + 1) % len
                } else if np == 0 {
                    len - 1
                } else {
                    np - 1
                };
                let cand_key = &ordered_keys[np];
                if let Some(ref view) = self.active_tab().committed
                    && let Some(row) = view
                        .ordered_indices
                        .iter()
                        .position(|&ei| view.snapshot.entry_key_matches(ei as usize, cand_key))
                {
                    found = Some((row, cand_key.clone()));
                    break;
                }
            }
            (np, found)
        };

        let Some((next_row, next_key)) = target_row else {
            self.inline_mode = None;
            self.pending_sync.inline_hide = true;
            if let Some(child_u16) = renamed_child_u16 {
                self.reveal_created_or_renamed(&dir, &child_u16, "Renamed item");
            } else {
                self.pending_sync.focus_target = Some(self.listview.hwnd);
            }
            return;
        };

        let lv_hwnd = self.listview.hwnd;
        let plan = {
            let idx = self.active_tab;
            let Some(ref mut view) = self.tabs[idx].committed else {
                return;
            };
            view.selected_keys.clear();
            view.selected_keys.insert(next_key.clone());
            view.focused_key = Some(next_key);
            SelectionSyncPlan {
                select_all: false,
                selected_rows: vec![next_row],
                focused_row: Some(next_row),
                top_anchor_row: None,
                ensure_visible_row: Some(next_row),
            }
        };
        let count = self
            .active_tab()
            .committed
            .as_ref()
            .map(|v| v.ordered_indices.len())
            .unwrap_or(0);
        self.listview.suppressing_sel_events = true;
        apply_virtual_count_and_selection(lv_hwnd, count, false, false, Some(&plan));
        self.listview.suppressing_sel_events = false;

        self.begin_inline_rename_row(next_row, ordered_keys, next_pos);
        self.refresh_chrome_only();
    }

    fn finish_rename(
        &mut self,
        dir: &WidePath,
        old_name_u16: &[u16],
        new_name: &str,
        expected_id: Option<FileIdentity>,
    ) {
        let old_path = dir.join_child(old_name_u16);
        let new_u16: Vec<u16> = new_name.encode_utf16().collect();
        let new_path = dir.join_child(&new_u16);
        if self
            .in_flight_ops()
            .blocks_rename(&old_path, Some(&new_path))
        {
            self.deferred_ui = Some(DeferredUiAction::MessageError {
                title: "Rename".to_string(),
                msg:
                    "Cannot rename because the source or target conflicts with an active transfer."
                        .to_string(),
            });
            return;
        }
        match rename_item_safe(dir, old_name_u16, new_name, expected_id) {
            Ok(renamed) => {
                let old_str = String::from_utf16_lossy(old_name_u16);
                let new_str = String::from_utf16_lossy(renamed.file_name_u16());
                if old_str != new_str {
                    self.undo_stack.push(UndoOp::Rename {
                        dir: dir.clone(),
                        old_name: old_str,
                        new_name: new_str,
                        identity: capture_file_identity(&renamed),
                    });
                }
                self.inline_mode = None;
                self.pending_sync.inline_hide = true;
                self.reveal_created_or_renamed(dir, renamed.file_name_u16(), "Renamed item");
            }
            Err(msg) => {
                self.deferred_ui = Some(DeferredUiAction::MessageError {
                    title: "Rename".to_string(),
                    msg,
                });
            }
        }
    }

    fn reveal_created_or_renamed(&mut self, dir: &WidePath, child_u16: &[u16], reason: &str) {
        let idx = self.active_tab;
        if self.tabs[idx].is_showing_search_results() || self.tabs[idx].search_in_progress {
            let text = self.tabs[idx].saved_filter.clone();
            self.status_banner_notice = Some(format!("{reason}."));
            self.apply_filter_text(text);
            self.pending_sync.focus_target = Some(self.listview.hwnd);
            return;
        }
        if !self.tabs[idx].saved_filter.is_empty() {
            let matches_now =
                CompiledQuery::compile(&self.tabs[idx].saved_filter, self.tabs[idx].search_regex)
                    .is_ok_and(|q| q.matches(child_u16));
            if !matches_now {
                self.suppress_edit_change = true;
                set_window_text_str(self.edit_filter, "");
                self.suppress_edit_change = false;
                self.tabs[idx].saved_filter.clear();
                self.status_banner_notice =
                    Some(format!("{reason}: cleared filter to reveal item."));
            }
        }
        let key = EntryKey::from_slice(child_u16);
        let target = Location::FsPath(dir.clone());
        let shows_dir = self.tabs[idx]
            .visible_location()
            .as_fs_path()
            .is_some_and(|p| eq_ignore_ascii_case_u16(p.as_slice(), dir.as_slice()));
        if shows_dir {
            // Refresh in place. A history move would restore the old selection instead.
            self.close_quicklook();
            let refresh = reveal_refresh_state(&self.tabs[idx], key);
            self.start_reveal_refresh(refresh, true);
        } else {
            self.start_navigation(idx, target, Some(key), None);
        }
        self.pending_sync.focus_target = Some(self.listview.hwnd);
    }

    fn perform_clipboard_copy_cut(&mut self, is_cut: bool) {
        let elig = self.active_eligibility(has_clipboard_files());
        let allowed = if is_cut { elig.can_cut } else { elig.can_copy };
        if !allowed {
            return;
        }
        if !is_cut
            && let Location::Archive { ref archive, .. } = *self.active_tab().visible_location()
        {
            let inner_items = self.collect_archive_inner_selection();
            if inner_items.is_empty() {
                return;
            }
            let archive_clone = archive.clone();
            let key = archive_clone.to_string_lossy().to_lowercase();
            let password = self.archive_passwords.get(&key).cloned();
            let tab_id = self.active_tab().tab_id;
            self.status_banner_notice = Some(format!(
                "Copying {} item(s) from archive…",
                inner_items.len()
            ));
            self.jobs.spawn_extract_archive_temp(
                tab_id,
                archive_clone,
                inner_items,
                password,
                ArchiveTempIntent::Copy,
            );
            self.pending_sync.repaint_main = true;
            return;
        }
        let Some(cap) = capture_selection(self.active_tab()) else {
            return;
        };
        if cap.sources.is_empty() {
            return;
        }
        self.self_clipboard_write = true;
        let res = write_clipboard_files(self.hwnd, &cap.sources, is_cut);
        if res.is_ok() {
            self.cut_paths.clear();
            if is_cut {
                for s in &cap.sources {
                    self.cut_paths.insert(s.to_wide_z());
                }
            }
            self.pending_sync.repaint_lv = true;
            self.refresh_chrome_only();
        } else if let Err(msg) = res {
            self.self_clipboard_write = false;
            self.deferred_ui = Some(DeferredUiAction::MessageError {
                title: "Clipboard".to_string(),
                msg,
            });
        }
    }

    fn perform_clipboard_paste(&mut self) {
        let elig = self.active_eligibility(has_clipboard_files());
        if !elig.can_paste {
            return;
        }
        let Some(dest_dir) = self
            .active_tab()
            .committed
            .as_ref()
            .and_then(|c| c.location.as_fs_path())
            .cloned()
        else {
            return;
        };
        let Some(clip) = read_clipboard_files(self.hwnd) else {
            return;
        };
        let in_flight = self.in_flight_ops();
        if in_flight.blocks_new_item_in_dir(&dest_dir)
            || in_flight.blocks_selection(&clip.paths, clip.is_move)
        {
            self.status_banner_notice = Some(
                "Skipped paste: items or destination conflict with an active transfer.".to_string(),
            );
            self.pending_sync.repaint_main = true;
            return;
        }
        self.dispatch_paste(clip, dest_dir);
    }

    /// Rename items of `dir`, given as old and new names. All get their new name or none does.
    fn dispatch_multi_rename(
        &mut self,
        dir: &WidePath,
        pairs: &[(String, String)],
        chosen: ChosenItems,
    ) {
        let path = |name: &str| dir.join_child(&name.encode_utf16().collect::<Vec<u16>>());
        let sources: Vec<WidePath> = pairs.iter().map(|(old_name, _)| path(old_name)).collect();
        let targets: Vec<WidePath> = pairs.iter().map(|(_, new_name)| path(new_name)).collect();
        let in_flight = self.in_flight_ops();
        let result = if in_flight.blocks_selection(&sources, true)
            || in_flight.blocks_selection(&targets, true)
        {
            Err("A file operation uses the same files. Try again when it is finished.".to_string())
        } else {
            let kept_selection = Some(self.keep_selection());
            let ops = self.ensure_ops_sta();
            let check = StepCheck::Chosen(chosen);
            ops.submit_rename(sources.clone(), targets, None, check, self.hwnd)
                .map(|op_id| {
                    let meta = PendingOpMeta {
                        sources,
                        dest: None,
                        suppress_undo: false,
                        undo_transition: None,
                        kept_selection,
                    };
                    self.pending_op_meta.insert(op_id, meta);
                    if let Some(ref tw) = self.transfer_win {
                        tw.set_queued_count(ops.queued_count());
                    }
                    self.refresh_chrome_only();
                    unsafe {
                        SetTimer(Some(self.hwnd), IDT_TRANSFER_SHOW, 180, None);
                    }
                })
                .map_err(|e| e.message())
        };
        if let Err(msg) = result {
            self.deferred_ui = Some(DeferredUiAction::MessageError {
                title: "Multi-Rename".to_string(),
                msg,
            });
        }
    }

    fn dispatch_transfer(
        &mut self,
        sources: Vec<WidePath>,
        dest: WidePath,
        is_move: bool,
        ole_obj: Option<IDataObject>,
    ) -> bool {
        let cut = ole_obj.map(|source| PastedCut {
            source: Some(source),
            clipboard: None,
        });
        self.dispatch_checked_transfer(sources, dest, is_move, cut, None)
    }

    /// `chosen` says what the sources were when the user chose them, if that was a while ago.
    fn dispatch_checked_transfer(
        &mut self,
        sources: Vec<WidePath>,
        dest: WidePath,
        is_move: bool,
        cut: Option<PastedCut>,
        chosen: Option<ChosenItems>,
    ) -> bool {
        let same_parent_copy = match validate_transfer_targets(&sources, &dest, is_move) {
            Ok(sp) => sp,
            Err(msg) => {
                self.deferred_ui = Some(DeferredUiAction::MessageError {
                    title: if is_move { "Move" } else { "Copy" }.to_string(),
                    msg,
                });
                return false;
            }
        };
        let verb = if is_move {
            WriteVerb::Move
        } else {
            WriteVerb::Copy
        };
        let ops = self.ensure_ops_sta();
        let sources_meta = sources.clone();
        let (to, keep_both) = (dest.clone(), same_parent_copy);
        let submitted = match chosen {
            Some(items) => ops.submit_chosen(verb, sources, to, keep_both, items, self.hwnd),
            None => ops.submit(verb, sources, Some(to), keep_both, self.hwnd),
        };
        match submitted {
            Ok(op_id) => {
                self.pending_op_meta.insert(
                    op_id,
                    PendingOpMeta {
                        sources: sources_meta,
                        dest: Some(dest.clone()),
                        suppress_undo: false,
                        undo_transition: None,
                        kept_selection: None,
                    },
                );
                self.pending_transfer_dest = Some((op_id, dest));
                if is_move && let Some(cut) = cut {
                    self.pasted_cuts.insert(op_id, cut);
                }
                if let Some(ref tw) = self.transfer_win {
                    tw.set_queued_count(ops.queued_count());
                }
                self.refresh_chrome_only();
                unsafe {
                    SetTimer(Some(self.hwnd), IDT_TRANSFER_SHOW, 180, None);
                }
                true
            }
            Err(e) => {
                self.deferred_ui = Some(DeferredUiAction::MessageError {
                    title: "Operation busy".to_string(),
                    msg: e.message(),
                });
                false
            }
        }
    }

    /// Paths of the selected junctions, symbolic links and mounted volumes.
    fn selected_links(&self) -> HashSet<WidePath> {
        let Some(view) = self.active_tab().committed.as_ref() else {
            return HashSet::new();
        };
        let snapshot = &view.snapshot;
        let entries = view.ordered_indices.iter().map(|&i| i as usize);
        entries
            .filter(|&i| snapshot.entries[i].is_symlink_or_junction())
            .filter(|&i| snapshot.is_idx_in_key_set(i, &view.selected_keys))
            .map(|i| snapshot.entry_full_path(i))
            .collect()
    }

    fn perform_recycle_delete(&mut self) {
        if matches!(self.active_tab().visible_location(), Location::RecycleBin) {
            self.perform_delete_from_recycle();
            return;
        }
        let elig = self.active_eligibility(has_clipboard_files());
        if !elig.can_delete {
            return;
        }
        let Some(cap) = capture_selection(self.active_tab()) else {
            return;
        };
        if cap.sources.is_empty() {
            return;
        }
        let links = self.selected_links();
        if let Err(reason) = check_listed_recycle_safety(&cap.sources, |p| links.contains(p)) {
            let folder_name = cap.committed_dir.display_name();
            self.deferred_ui = Some(DeferredUiAction::ConfirmPermanentDelete {
                sources: cap.sources,
                folder_name,
                reason: Some(reason),
                veto: None,
            });
            return;
        }
        if !self.settings.confirm_recycle_delete {
            let sources = cap.sources;
            let sources_meta = sources.clone();
            let hwnd_main = self.hwnd;
            let ops = self.ensure_ops_sta();
            match ops.submit(WriteVerb::Recycle, sources, None, false, hwnd_main) {
                Ok(op_id) => {
                    self.pending_op_meta.insert(
                        op_id,
                        PendingOpMeta {
                            sources: sources_meta,
                            dest: None,
                            suppress_undo: false,
                            undo_transition: None,
                            kept_selection: None,
                        },
                    );
                    if let Some(ref tw) = self.transfer_win {
                        tw.set_queued_count(ops.queued_count());
                    }
                    self.refresh_chrome_only();
                    unsafe {
                        SetTimer(Some(hwnd_main), IDT_TRANSFER_SHOW, 180, None);
                    }
                }
                Err(e) => {
                    self.deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Delete".to_string(),
                        msg: e.message(),
                    });
                }
            }
            return;
        }
        let folder_name = cap.committed_dir.display_name();
        self.deferred_ui = Some(DeferredUiAction::ConfirmRecycle {
            sources: cap.sources,
            folder_name,
        });
    }

    fn perform_permanent_delete(&mut self) {
        if matches!(self.active_tab().visible_location(), Location::RecycleBin) {
            self.perform_delete_from_recycle();
            return;
        }
        let elig = self.active_eligibility(has_clipboard_files());
        if !elig.can_delete {
            return;
        }
        let Some(cap) = capture_selection(self.active_tab()) else {
            return;
        };
        if cap.sources.is_empty() {
            return;
        }
        let folder_name = cap.committed_dir.display_name();
        self.deferred_ui = Some(DeferredUiAction::ConfirmPermanentDelete {
            sources: cap.sources,
            folder_name,
            reason: None,
            veto: None,
        });
    }

    /// Report an operation that ran with administrator rights. It does not say what it did, and may
    /// have merged folders even if it failed, so after a copy or move no step that was made before
    /// it ended is safe to use.
    fn finish_elevated_op(&mut self, verb: ElevatedVerb, result: Result<(), ElevatedFailure>) {
        let mut cleared = "";
        let nothing_started = result.as_ref().is_err_and(|e| e.nothing_started);
        if matches!(verb, ElevatedVerb::Copy | ElevatedVerb::Move) && !nothing_started {
            let mut had_history = self.undo_stack.can_undo() || self.undo_stack.can_redo();
            self.undo_stack.clear();
            for meta in self.pending_op_meta.values_mut() {
                had_history |= meta.undo_transition.take().is_some();
            }
            // Moves and deletes that ran meanwhile report later and must not be recorded.
            self.no_undo_through = self.ops_sta.as_ref().map_or(0, |o| o.last_operation_id());
            if had_history {
                cleared = " Earlier undo steps were cleared.";
            }
        }
        match result {
            Ok(()) => {
                self.status_banner_notice = Some(format!("Completed elevated operation.{cleared}"));
                let active = self.active_tab;
                self.start_in_place_refresh(active, true);
            }
            Err(e) => {
                self.deferred_ui = Some(DeferredUiAction::MessageError {
                    title: "Elevated operation failed".to_string(),
                    msg: format!("{}{cleared}", e.message),
                });
            }
        }
    }

    fn handle_ops_done(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), IDT_TRANSFER_SHOW);
        }
        if let Some(tw) = self.transfer_win.take() {
            self.pending_sync.close_transfer_win = Some(tw);
        }
        let Some(ops) = self.ops_sta.as_ref().map(Arc::clone) else {
            return;
        };
        while let Some(res) = ops.pop_result() {
            let (ok, skip, cancel, fail, unk) = res.summary_counts();
            let mut op_meta = self.pending_op_meta.remove(&res.operation_id);

            if let Some(cut) = self.pasted_cuts.remove(&res.operation_id)
                && should_acknowledge_ole_move(&res)
            {
                self.moved_cuts.push(cut);
            }
            let submitted_dest = if let Some(ref meta) = op_meta
                && meta.dest.is_some()
            {
                meta.dest.clone()
            } else if let Some((op_id, dest)) = self.pending_transfer_dest.take() {
                if op_id == res.operation_id {
                    Some(dest)
                } else {
                    self.pending_transfer_dest = Some((op_id, dest));
                    None
                }
            } else {
                None
            };

            let suppress_undo = op_meta.as_ref().is_some_and(|m| m.suppress_undo);
            let step = op_meta
                .as_ref()
                .and_then(|m| m.undo_transition.clone())
                .map(|transition| self.undo_stack.settle(transition, &res));
            // Only Undo and Redo run without recording a new step.
            let is_history_step = suppress_undo;
            let is_history_move = is_history_step && res.verb == WriteVerb::Move;
            let suppress_undo = suppress_undo || res.operation_id <= self.no_undo_through;
            // Before this operation's own step is pushed: that one covers unmerged items only.
            let merge_note = self.undo_stack.clear_after_merge(res.merged_into_existing);
            if merge_note.is_some() {
                // A queued Undo or Redo must not put an older step back when it finishes.
                for meta in self.pending_op_meta.values_mut() {
                    meta.undo_transition = None;
                }
            }
            if res.verb == WriteVerb::Move && ok > 0 {
                // Not `completed_pairs`: merged folders are moved without an undo pair.
                for o in &res.outcomes {
                    if o.status == ItemStatus::Completed {
                        self.cut_paths
                            .remove(&WidePath::from_str_lossless(&o.source).to_wide_z());
                    }
                }
                if !suppress_undo && !res.completed_pairs.is_empty() {
                    self.undo_stack.push(UndoOp::Move {
                        items: res.completed_pairs.clone(),
                        identities: res.identities.clone(),
                    });
                }
            }
            if res.verb == WriteVerb::Rename
                && !suppress_undo
                && let Some(dir) = res.completed_pairs.first().and_then(|(p, _)| p.parent())
            {
                let name = |p: &WidePath| String::from_utf16_lossy(p.file_name_u16());
                let pairs = res.completed_pairs.iter();
                self.undo_stack.push(UndoOp::BatchRename {
                    dir,
                    items: pairs.map(|(from, to)| (name(from), name(to))).collect(),
                    identities: res.identities.clone(),
                });
            }
            if res.verb == WriteVerb::Recycle
                && ok > 0
                && !suppress_undo
                && !res.completed_pairs.is_empty()
            {
                self.undo_stack.push(UndoOp::Recycle {
                    pairs: res.completed_pairs.clone(),
                    identities: Vec::new(),
                });
            }

            if is_history_move {
                let how = match &step {
                    Some(step) if step.is_undo => "back",
                    _ => "again",
                };
                self.status_banner_notice = Some(format!("Moved {ok} item(s) {how}."));
                self.last_transfer_reveal = None;
                self.status_action_label = None;
            } else if matches!(res.verb, WriteVerb::Copy | WriteVerb::Move) && ok > 0 {
                let dest_dir = submitted_dest.or_else(|| {
                    res.outcomes.iter().find_map(|o| {
                        if o.status == ItemStatus::Completed {
                            o.destination
                                .as_deref()
                                .and_then(|s| WidePath::from_str_lossless(s).parent())
                        } else {
                            None
                        }
                    })
                });
                if let Some(dest_dir) = dest_dir {
                    self.record_recent_destination(&dest_dir);
                    let keys: Vec<EntryKey> = res
                        .outcomes
                        .iter()
                        .filter(|o| o.status == ItemStatus::Completed)
                        .filter_map(|o| o.destination.as_deref())
                        .map(|dstr| {
                            let wp = WidePath::from_str_lossless(dstr);
                            EntryKey::from_slice(wp.file_name_u16())
                        })
                        .collect();
                    let verb_word = if res.verb == WriteVerb::Move {
                        "Moved"
                    } else {
                        "Copied"
                    };
                    let noun = if ok == 1 { "item" } else { "items" };
                    self.status_banner_notice = Some(format!(
                        "{verb_word} {ok} {noun} to \"{}\".",
                        dest_dir.display_name()
                    ));
                    self.last_transfer_reveal = Some((dest_dir, keys));
                    self.status_action_label = Some("Show files".to_string());
                }
            } else if matches!(
                res.verb,
                WriteVerb::CompressZip | WriteVerb::Compress7z | WriteVerb::ExtractArchive
            ) && ok > 0
            {
                let noun = if ok == 1 { "item" } else { "items" };
                if res.verb == WriteVerb::ExtractArchive {
                    if let Some(dest_dir) =
                        submitted_dest.or_else(|| res.affected_locations.first().cloned())
                    {
                        self.record_recent_destination(&dest_dir);
                        let keys: Vec<EntryKey> = res
                            .outcomes
                            .iter()
                            .filter(|o| o.status == ItemStatus::Completed)
                            .filter_map(|o| o.destination.as_deref())
                            .map(|dstr| {
                                let wp = WidePath::from_str_lossless(dstr);
                                EntryKey::from_slice(wp.file_name_u16())
                            })
                            .collect();
                        self.status_banner_notice = Some(format!(
                            "Extracted {ok} {noun} to \"{}\".",
                            dest_dir.display_name()
                        ));
                        self.last_transfer_reveal = Some((dest_dir, keys));
                        self.status_action_label = Some("Show files".to_string());
                    }
                } else {
                    let arch_path = res
                        .outcomes
                        .iter()
                        .find_map(|o| o.destination.as_deref())
                        .map(WidePath::from_str_lossless);
                    let arch_name = arch_path
                        .as_ref()
                        .map(|p| p.display_name())
                        .unwrap_or_else(|| "archive".to_string());
                    let reveal_dir = submitted_dest
                        .or_else(|| arch_path.as_ref().and_then(|p| p.parent()))
                        .or_else(|| res.affected_locations.first().cloned());
                    self.status_banner_notice =
                        Some(format!("Compressed {ok} {noun} into \"{arch_name}\"."));
                    if let Some(dir) = reveal_dir {
                        let keys = arch_path
                            .map(|p| vec![EntryKey::from_slice(p.file_name_u16())])
                            .unwrap_or_default();
                        self.last_transfer_reveal = Some((dir, keys));
                        self.status_action_label = Some("Show files".to_string());
                    } else {
                        self.last_transfer_reveal = None;
                        self.status_action_label = None;
                    }
                }
            } else if res.verb == WriteVerb::PermanentDelete && ok > 0 {
                let noun = if ok == 1 { "item" } else { "items" };
                self.status_banner_notice = Some(format!("Permanently deleted {ok} {noun}."));
                self.last_transfer_reveal = None;
                self.status_action_label = None;
            } else if res.verb == WriteVerb::Recycle && ok > 0 {
                let noun = if ok == 1 { "item" } else { "items" };
                self.status_banner_notice = Some(format!("Moved {ok} {noun} to Recycle Bin."));
                self.last_transfer_reveal = None;
                self.status_action_label = None;
            } else if res.verb == WriteVerb::Rename && ok > 0 {
                let how = match &step {
                    Some(step) if step.is_undo => " back",
                    Some(_) => " again",
                    None => "",
                };
                self.status_banner_notice = Some(format!("Renamed {ok} item(s){how}."));
                self.last_transfer_reveal = None;
                self.status_action_label = None;
            } else if res.verb == WriteVerb::RemoveFolder && ok > 0 {
                let name = res.outcomes.first().map(|o| o.source.as_str());
                let name = WidePath::from_str_lossless(name.unwrap_or_default()).display_name();
                self.status_banner_notice = Some(format!("Undid creation of '{name}'."));
                self.last_transfer_reveal = None;
                self.status_action_label = None;
            } else if step.is_some() && ok == 0 {
                // Its notice said that the step was on its way. The message below says why not.
                self.status_banner_notice = None;
                self.last_transfer_reveal = None;
                self.status_action_label = None;
            } else if res.verb == WriteVerb::RestoreRecycle && ok > 0 {
                let noun = if ok == 1 { "item" } else { "items" };
                self.status_banner_notice = Some(format!("Restored {ok} {noun} from Recycle Bin."));
                self.last_transfer_reveal = None;
                self.status_action_label = None;
            } else if res.verb == WriteVerb::DeleteFromRecycle && ok > 0 {
                let noun = if ok == 1 { "item" } else { "items" };
                self.status_banner_notice =
                    Some(format!("Permanently deleted {ok} {noun} from Recycle Bin."));
                self.last_transfer_reveal = None;
                self.status_action_label = None;
            } else if res.verb == WriteVerb::EmptyRecycleBin {
                if res.aborted && ok > 0 {
                    let noun = if ok == 1 { "item" } else { "items" };
                    self.status_banner_notice = Some(format!(
                        "Emptied {ok} {noun} from Recycle Bin before cancelling."
                    ));
                    self.last_transfer_reveal = None;
                    self.status_action_label = None;
                } else if !res.aborted && fail == 0 && skip == 0 && unk == 0 {
                    self.status_banner_notice = Some(if ok > 0 {
                        "Emptied Recycle Bin.".to_string()
                    } else {
                        "Recycle Bin is already empty.".to_string()
                    });
                    self.last_transfer_reveal = None;
                    self.status_action_label = None;
                }
            }

            // Record bounded in-memory session history for reopening outcomes and revealing targets.
            {
                let summary = self.status_banner_notice.clone().unwrap_or_else(|| {
                    let verb_label = match res.verb {
                        WriteVerb::Copy => "Copy",
                        WriteVerb::Move => "Move",
                        WriteVerb::Recycle => "Recycle",
                        WriteVerb::PermanentDelete => "Delete",
                        WriteVerb::RestoreRecycle => "Restore",
                        WriteVerb::DeleteFromRecycle => "Delete from Recycle Bin",
                        WriteVerb::EmptyRecycleBin => "Empty Recycle Bin",
                        WriteVerb::CompressZip => "Compress to ZIP",
                        WriteVerb::Compress7z => "Compress to 7z",
                        WriteVerb::ExtractArchive => "Extract archive",
                        WriteVerb::Rename => "Rename",
                        WriteVerb::RemoveFolder => "Remove folder",
                    };
                    if res.aborted {
                        format!("{verb_label} cancelled ({ok} completed)")
                    } else if fail > 0 {
                        format!("{verb_label}: {ok} completed, {fail} failed")
                    } else if skip > 0 {
                        format!("{verb_label}: {ok} completed, {skip} skipped")
                    } else {
                        format!("{verb_label}: {ok} completed")
                    }
                });
                let mut detail_lines = Vec::new();
                detail_lines.push(format!(
                    "Completed: {ok}  •  Skipped: {skip}  •  Failed: {fail}{}",
                    if res.aborted { "  •  Cancelled" } else { "" }
                ));
                let mut issue_lines = 0usize;
                for outcome in &res.outcomes {
                    if outcome.status != ItemStatus::Completed {
                        if issue_lines < 8 {
                            match outcome.status {
                                ItemStatus::Failed(hr) => {
                                    detail_lines.push(format!(
                                        "• [Failed 0x{:08X}] {}",
                                        hr as u32, outcome.source
                                    ));
                                }
                                ItemStatus::Skipped => {
                                    detail_lines.push(format!("• [Skipped] {}", outcome.source));
                                }
                                ItemStatus::Cancelled => {
                                    detail_lines.push(format!("• [Cancelled] {}", outcome.source));
                                }
                                ItemStatus::Unknown => {
                                    detail_lines.push(format!("• [Unknown] {}", outcome.source));
                                }
                                ItemStatus::Completed => {}
                            }
                        }
                        issue_lines += 1;
                    }
                }
                if issue_lines > 8 {
                    detail_lines.push(format!("… and {} more item(s).", issue_lines - 8));
                }
                let has_issues = fail > 0 || skip > 0 || unk > 0 || res.aborted;
                self.recent_ops.push(
                    summary,
                    detail_lines.join("\n"),
                    self.last_transfer_reveal.clone(),
                    has_issues,
                );
            }

            if let Some(note) = merge_note {
                self.status_banner_notice = Some(match self.status_banner_notice.take() {
                    Some(done) if ok > 0 => format!("{done} {note}"),
                    _ => note.to_string(),
                });
            }

            if ok > 0
                && matches!(
                    res.verb,
                    WriteVerb::Copy
                        | WriteVerb::Move
                        | WriteVerb::PermanentDelete
                        | WriteVerb::Recycle
                        | WriteVerb::RestoreRecycle
                        | WriteVerb::DeleteFromRecycle
                        | WriteVerb::EmptyRecycleBin
                        | WriteVerb::CompressZip
                        | WriteVerb::Compress7z
                        | WriteVerb::ExtractArchive
                )
            {
                invalidate_drive_space_cache(&mut self.drives);
                if matches!(self.active_tab().visible_location(), Location::ThisPc) {
                    self.maybe_refresh_drives(true);
                }
            }

            for loc in &res.affected_locations {
                self.inactive_cache.mark_dirty_for_path(loc);
            }

            let recycle_touched = matches!(
                res.verb,
                WriteVerb::Recycle
                    | WriteVerb::RestoreRecycle
                    | WriteVerb::DeleteFromRecycle
                    | WriteVerb::EmptyRecycleBin
            );

            // Refresh all open tabs matching affected locations without stealing focus
            for idx in 0..self.tabs.len() {
                let is_search_tab =
                    self.tabs[idx].is_showing_search_results() || self.tabs[idx].search_in_progress;
                let fs_matches = self.tabs[idx]
                    .visible_location()
                    .as_fs_path()
                    .is_some_and(|p| {
                        res.affected_locations.iter().any(|ap| {
                            if is_search_tab {
                                ap.is_same_or_descendant_of(p)
                            } else {
                                eq_ignore_ascii_case_u16(p.as_slice(), ap.as_slice())
                            }
                        })
                    });
                let matches = fs_matches
                    || (recycle_touched
                        && matches!(self.tabs[idx].visible_location(), Location::RecycleBin));
                if matches {
                    if idx == self.active_tab {
                        if self.tabs[idx].pending.is_some()
                            || (!is_search_tab
                                && self.tabs[idx]
                                    .committed
                                    .as_ref()
                                    .is_some_and(|c| c.is_streaming))
                        {
                            self.tabs[idx].dirty_during_pending = true;
                        } else if !is_search_tab && let Some(ref mut refresh) = self.refresh {
                            refresh.rerun_now = true;
                        } else {
                            self.start_in_place_refresh(idx, true);
                        }
                    } else {
                        self.tabs[idx].last_dirty = true;
                        if let Some(ref mut c) = self.tabs[idx].committed {
                            c.is_dirty = true;
                        }
                        if let Some(ref mut b) = self.tabs[idx].saved_base_view {
                            b.is_dirty = true;
                        }
                    }
                }
            }
            if ok > 0
                && let Some(kept) = op_meta.as_mut().and_then(|m| m.kept_selection.take())
            {
                self.reselect_moved(kept, &res.completed_pairs);
            }

            if res.aborted
                || skip > 0
                || cancel > 0
                || fail > 0
                || unk > 0
                || res.error_message.is_some()
                || step.as_ref().is_some_and(|s| s.problem.is_some())
            {
                // Also for a step of a history that was cleared while the step ran.
                if step.is_none()
                    && let Some(refusal) = res.refusal
                {
                    self.deferred_ui = Some(DeferredUiAction::MessageError {
                        title: match res.verb {
                            _ if is_history_step => "Undo or Redo",
                            WriteVerb::Move => "Move",
                            WriteVerb::Copy => "Copy",
                            _ => "Multi-Rename",
                        }
                        .to_string(),
                        msg: refusal.message,
                    });
                    continue;
                }
                if res.verb == WriteVerb::ExtractArchive
                    && let Some(wrong_prev) = res.archive_password_needed
                    && let Some(ref meta) = op_meta
                    && let (Some(archive), Some(dest)) = (meta.sources.first(), meta.dest.as_ref())
                {
                    if wrong_prev {
                        self.archive_passwords
                            .remove(&archive.to_string_lossy().to_lowercase());
                    }
                    self.deferred_ui = Some(DeferredUiAction::ArchiveExtractPasswordPrompt {
                        sources: meta.sources.clone(),
                        destination: dest.clone(),
                        wrong_prev,
                    });
                    continue;
                }
                if let Some(prompt) = res.recycle_veto_prompt() {
                    self.deferred_ui = Some(DeferredUiAction::ConfirmPermanentDelete {
                        sources: res.recycle_vetoed.into_iter().map(|i| i.path).collect(),
                        folder_name: String::new(),
                        reason: None,
                        veto: Some(prompt),
                    });
                    continue;
                }
                let elev_verb = match res.verb {
                    WriteVerb::Copy => Some(ElevatedVerb::Copy),
                    WriteVerb::Move => Some(ElevatedVerb::Move),
                    WriteVerb::PermanentDelete => Some(ElevatedVerb::Delete),
                    WriteVerb::Recycle => Some(ElevatedVerb::Recycle),
                    _ => None,
                };
                // The elevated operation goes by path only. It knows neither the exact targets of a
                // step nor what its items are, and would not update the history.
                if !is_history_step
                    && let Some(ev) = elev_verb
                    && let Some(meta) = op_meta
                {
                    let sources = access_denied_sources(&meta.sources, &res.outcomes);
                    if !sources.is_empty() {
                        let others = res.outcomes.len().saturating_sub(ok + sources.len());
                        self.deferred_ui = Some(DeferredUiAction::ConfirmElevatedRetry {
                            verb: ev,
                            detail: elevated_retry_detail(
                                sources.len(),
                                others,
                                res.error_message.as_deref(),
                            ),
                            sources,
                            dest: meta.dest,
                        });
                        continue;
                    }
                }
                if let Some(step) = step {
                    if let Some(msg) = step.problem {
                        self.deferred_ui = Some(DeferredUiAction::MessageError {
                            title: if step.is_undo { "Undo" } else { "Redo" }.to_string(),
                            msg,
                        });
                    }
                    continue;
                }
                let summary = format_operation_summary(&res);
                self.deferred_ui = Some(DeferredUiAction::OperationSummary {
                    title: summary.0,
                    heading: summary.1,
                    body: summary.2,
                    details: summary.3,
                    icon: summary.4,
                    copy_text: summary.5,
                });
            }
        }

        if self.ops_is_busy() {
            unsafe {
                SetTimer(Some(self.hwnd), IDT_TRANSFER_SHOW, 180, None);
            }
        }
        self.layout_children();
        self.pending_sync.repaint_main = true;

        if self.close_after_ops && !self.ops_is_busy() {
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// The model comes first: the control follows it only when the pending changes are applied.
    fn focused_entry_index(&self, view: &CommittedView) -> Option<usize> {
        let at_row = self
            .listview
            .focused_row()
            .and_then(|row| view.entry_index_at_row(row));
        match &view.focused_key {
            Some(key) => at_row
                .filter(|&ei| view.snapshot.entry_key_matches(ei, key))
                .or_else(|| view.shown_entry(key)),
            None => at_row,
        }
    }

    fn focused_row_target(&self) -> Option<(bool, WidePath)> {
        let tab = self.active_tab();
        let view = tab.committed.as_ref()?;
        let ei = self.focused_entry_index(view)?;
        let rec = &view.snapshot.entries[ei];
        let name_u16 = view.snapshot.name_slice(ei);
        match &view.location {
            Location::ThisPc => Some((true, WidePath::from_slice(name_u16))),
            Location::RecycleBin | Location::FsPath(_) => {
                Some((rec.is_dir(), view.snapshot.entry_full_path(ei)))
            }
            Location::Archive { .. } => None,
        }
    }

    fn focused_archive_entry(&self) -> Option<(bool, WidePath, String)> {
        let tab = self.active_tab();
        let view = tab.committed.as_ref()?;
        let Location::Archive {
            ref archive,
            ref inner,
        } = view.location
        else {
            return None;
        };
        let ei = self.focused_entry_index(view)?;
        let rec = &view.snapshot.entries[ei];
        let name = String::from_utf16_lossy(view.snapshot.name_slice(ei));
        Some((rec.is_dir(), archive.clone(), join_inner_path(inner, &name)))
    }

    fn collect_archive_inner_selection(&self) -> Vec<String> {
        let Some(ref view) = self.active_tab().committed else {
            return Vec::new();
        };
        let Location::Archive { ref inner, .. } = view.location else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for &ei_u32 in &view.ordered_indices {
            let ei = ei_u32 as usize;
            let key = view.snapshot.entry_key(ei);
            if view.selected_keys.contains(&key) {
                let name = String::from_utf16_lossy(view.snapshot.name_slice(ei));
                out.push(join_inner_path(inner, &name));
            }
        }
        out
    }

    fn single_selected_or_focused_archive(&self) -> Option<WidePath> {
        if let Location::Archive { ref archive, .. } = *self.active_tab().visible_location() {
            return Some(archive.clone());
        }
        if let Some(cap) = capture_selection(self.active_tab())
            && cap.sources.len() == 1
            && is_archive_path(&cap.sources[0]).is_some()
        {
            return Some(cap.sources[0].clone());
        }
        if let Some((false, target)) = self.focused_row_target()
            && is_archive_path(&target).is_some()
        {
            return Some(target);
        }
        None
    }

    fn submit_archive_op(
        &mut self,
        verb: WriteVerb,
        sources: Vec<WidePath>,
        destination: WidePath,
        reveal_dir: WidePath,
    ) {
        let cached_pw = if verb == WriteVerb::ExtractArchive {
            sources
                .first()
                .and_then(|p| {
                    self.archive_passwords
                        .get(&p.to_string_lossy().to_lowercase())
                })
                .cloned()
        } else {
            None
        };
        let ops = self.ensure_ops_sta();
        match ops.submit_with_password(
            verb,
            sources.clone(),
            Some(destination.clone()),
            false,
            self.hwnd,
            cached_pw,
        ) {
            Ok(op_id) => {
                self.pending_op_meta.insert(
                    op_id,
                    PendingOpMeta {
                        sources,
                        dest: Some(destination),
                        suppress_undo: true,
                        undo_transition: None,
                        kept_selection: None,
                    },
                );
                self.pending_transfer_dest = Some((op_id, reveal_dir));
                if let Some(ref tw) = self.transfer_win {
                    tw.set_queued_count(ops.queued_count());
                }
                self.refresh_chrome_only();
                unsafe {
                    SetTimer(Some(self.hwnd), IDT_TRANSFER_SHOW, 180, None);
                }
            }
            Err(e) => {
                self.deferred_ui = Some(DeferredUiAction::MessageError {
                    title: "Operation busy".to_string(),
                    msg: e.message(),
                });
            }
        }
    }

    fn perform_compress(&mut self, format: ArchiveFormat) {
        let in_flight = self.in_flight_ops();
        let Some(cap) = capture_conflict_free_selection(self.active_tab(), &in_flight, false)
        else {
            return;
        };
        if in_flight.blocks_new_item_in_dir(&cap.committed_dir) {
            return;
        }
        let dest = unique_archive_destination(&cap.sources, &cap.committed_dir, format);
        if in_flight.conflicts_with_proposed_child(&dest) {
            return;
        }
        let verb = match format {
            ArchiveFormat::Zip => WriteVerb::CompressZip,
            ArchiveFormat::SevenZ => WriteVerb::Compress7z,
            ArchiveFormat::Tar | ArchiveFormat::TarGz => {
                self.status_banner_notice = Some(
                    "TAR archives are read/extract only; use ZIP or 7z to compress.".to_string(),
                );
                self.pending_sync.repaint_main = true;
                return;
            }
        };
        self.submit_archive_op(verb, cap.sources, dest, cap.committed_dir);
    }

    fn perform_extract_here(&mut self) {
        let Some(archive) = self.single_selected_or_focused_archive() else {
            return;
        };
        let Some(dest) = archive.parent() else {
            return;
        };
        let in_flight = self.in_flight_ops();
        if in_flight.blocks_selection(std::slice::from_ref(&archive), false)
            || in_flight.blocks_new_item_in_dir(&dest)
        {
            return;
        }
        self.submit_archive_op(WriteVerb::ExtractArchive, vec![archive], dest.clone(), dest);
    }

    fn perform_extract_to_subfolder(&mut self) {
        let Some(archive) = self.single_selected_or_focused_archive() else {
            return;
        };
        let dest = unique_extract_subfolder(&archive);
        let in_flight = self.in_flight_ops();
        if in_flight.blocks_selection(std::slice::from_ref(&archive), false)
            || dest
                .parent()
                .is_some_and(|p| in_flight.blocks_new_item_in_dir(&p))
        {
            return;
        }
        self.submit_archive_op(WriteVerb::ExtractArchive, vec![archive], dest.clone(), dest);
    }

    fn perform_extract_to_folder(&mut self) {
        let Some(archive) = self.single_selected_or_focused_archive() else {
            return;
        };
        let in_flight = self.in_flight_ops();
        if in_flight.blocks_selection(std::slice::from_ref(&archive), false) {
            return;
        }
        let inner_filter = self.collect_archive_inner_selection();
        self.deferred_ui = Some(DeferredUiAction::PickExtractFolder {
            archive,
            inner_filter,
        });
    }

    fn select_all_visible(&mut self) {
        let idx = self.active_tab;
        if let Some(ref mut view) = self.tabs[idx].committed {
            view.selected_keys.clear();
            for &ei in &view.ordered_indices {
                view.selected_keys
                    .insert(view.snapshot.entry_key(ei as usize));
            }
            self.sync_active_selection_only();
            self.refresh_chrome_only();
        }
    }

    fn cycle_focus_region(&mut self, forward: bool) {
        let cur = unsafe { GetFocus() };
        let tree_vis = self.tree_rect.right > self.tree_rect.left;
        let mut order: Vec<HWND> = Vec::with_capacity(4);
        order.push(self.hwnd); // chrome / tabs / toolbar
        if self.address_editing {
            order.push(self.edit_address);
        } else if is_hwnd_visible(self.edit_filter) {
            order.push(self.edit_filter);
        }
        if tree_vis {
            order.push(self.treeview.hwnd);
        }
        order.push(self.active_list_hwnd());

        // The name editor belongs to the list.
        let cur = if cur == self.edit_inline {
            self.active_list_hwnd()
        } else {
            cur
        };
        let pos = order.iter().position(|&h| h == cur);
        let next_idx = match pos {
            Some(i) if forward => (i + 1) % order.len(),
            Some(i) => {
                if i == 0 {
                    order.len() - 1
                } else {
                    i - 1
                }
            }
            None => 0,
        };
        let target = order[next_idx];
        if target == self.hwnd {
            self.focused_chrome_idx = Some(0);
        } else {
            self.focused_chrome_idx = None;
        }
        // Not SetFocus here: it notifies this window at once, and the address box and the rename
        // editor must be able to close themselves when they lose the focus.
        self.pending_sync.focus_target = Some(target);
    }

    fn launch_everything_current(&mut self) {
        let Some(dir) = self.active_tab().visible_location().as_fs_path().cloned() else {
            self.deferred_ui = Some(DeferredUiAction::MessageInfo {
                title: "Everything".to_string(),
                msg: "Open a filesystem folder to search it in Everything.".to_string(),
            });
            return;
        };
        self.launch_everything_dir(&dir);
    }

    fn launch_everything_dir(&mut self, dir: &WidePath) {
        let initial_query = self.active_tab().saved_filter.trim().to_string();
        let query_opt = if initial_query.is_empty() {
            None
        } else {
            Some(initial_query.as_str())
        };
        if let Err(e) = launch_everything_for_dir_with_query(
            self.settings.everything_mode,
            &self.settings.everything_custom_path,
            dir,
            query_opt,
        ) {
            self.everything_available = Some(false);
            self.deferred_ui = Some(DeferredUiAction::MessageInfo {
                title: "Everything unavailable".to_string(),
                msg: format!(
                    "{e}\n\nYou can locate Everything.exe under More -> Everything settings."
                ),
            });
        }
    }

    fn prepare_everything_menu(&mut self) {
        let items = vec![
            PopupMenuItem::new(IDM_CMD_EV_AUTO, "Auto-detect in Program Files")
                .checked(self.settings.everything_mode == EverythingMode::Auto)
                .into(),
            PopupMenuItem::new(IDM_CMD_EV_CHOOSE, "Locate Everything.exe…")
                .glyph(0xE8B7)
                .checked(self.settings.everything_mode == EverythingMode::Custom)
                .into(),
            PopupMenuItem::new(IDM_CMD_EV_DISABLE, "Disable Everything integration")
                .glyph(0xE711)
                .checked(self.settings.everything_mode == EverythingMode::Disabled)
                .into(),
        ];
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt,
            kind: PopupKind::EverythingConfig,
            pin_path: None,
        });
    }

    fn is_path_pinned(&self, path: &WidePath) -> bool {
        let target_str = path.to_string_lossy();
        self.settings
            .pins
            .iter()
            .any(|pin| pin.path.eq_ignore_ascii_case(&target_str))
    }

    fn persist_pins(&mut self) {
        self.settings.pins_seeded = true;
        self.dirty_settings.pins = true;
        let pins = self.settings.pins.clone();
        self.treeview.set_pins(&pins);
        self.request_missing_tree_icons();
        self.pending_sync.repaint_tv = true;
        self.request_settings_save();
        self.schedule_jump_list(true);
    }

    fn toggle_pin_path(&mut self, target_path: &WidePath) {
        let target_str = target_path.to_string_lossy();
        if let Some(pos) = self
            .settings
            .pins
            .iter()
            .position(|pin| pin.path.eq_ignore_ascii_case(&target_str))
        {
            self.settings.pins.remove(pos);
        } else {
            self.settings.pins.push(PinEntry {
                label: target_path.display_name(),
                path: target_str,
            });
        }
        self.persist_pins();
    }

    fn remove_pin_at(&mut self, index: usize) {
        if index < self.settings.pins.len() {
            self.settings.pins.remove(index);
            self.persist_pins();
        }
    }

    fn move_pin(&mut self, index: usize, delta: isize) {
        if index >= self.settings.pins.len() {
            return;
        }
        let Some(target) = index.checked_add_signed(delta) else {
            return;
        };
        if target >= self.settings.pins.len() {
            return;
        }
        self.settings.pins.swap(index, target);
        self.persist_pins();
    }

    /// Zero-I/O check: returns `true` when every dragged path is present in the active tab's
    /// in-memory snapshot and none of them are directories, so hovering over the Pinned section
    /// immediately declines non-folder drags without touching disk.
    fn all_sources_known_non_dirs_in_active_tab(&self, sources: &[WidePath]) -> bool {
        if sources.is_empty() {
            return true;
        }
        let Some(dir) = self.active_tab().visible_location().as_fs_path() else {
            return false;
        };
        let Some(committed) = self.active_tab().committed.as_ref() else {
            return false;
        };
        let mut matched_all = true;
        for src in sources {
            let Some(parent) = src.parent() else {
                return false;
            };
            if parent != *dir {
                return false;
            }
            let key = crate::model::entry::EntryKey::from_slice(src.file_name_u16());
            if let Some(idx) = committed.snapshot.find_by_key(&key) {
                if committed.snapshot.entries[idx].is_dir() {
                    return false;
                }
            } else {
                matched_all = false;
            }
        }
        matched_all
    }

    fn handle_pin_folder_drop(&mut self, sources: Vec<WidePath>, slot: usize) -> bool {
        let mut dirs = Vec::new();
        for wp in sources {
            let ext = wp.to_extended_wide_z();
            let attrs = unsafe { GetFileAttributesW(windows::core::PCWSTR(ext.as_ptr())) };
            if attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
                dirs.push(wp);
            }
        }
        if dirs.is_empty() {
            self.status_banner_notice =
                Some("Only folders can be pinned to the sidebar.".to_string());
            self.refresh_chrome_only();
            return false;
        }
        let changed = apply_pin_folder_drop(&mut self.settings.pins, &dirs, Some(slot));
        if changed {
            self.persist_pins();
        }
        true
    }

    fn toggle_pin(&mut self) {
        let Some(target_path) = self.active_tab().visible_location().as_fs_path().cloned() else {
            return;
        };
        self.toggle_pin_path(&target_path);
    }

    fn toggle_pin_focused_folder(&mut self) {
        if let Some((true, path)) = self.focused_row_target() {
            self.toggle_pin_path(&path);
        }
    }

    fn quicklook_open_label(&mut self, target: &WidePath, is_dir: bool) -> &'static str {
        if is_dir {
            return "Open folder";
        }
        match default_open_companion(&file_ext_lower(target), false) {
            Some(app) if self.is_companion_available(app) => match app {
                CompanionApp::LightFrame => "Open in LightFrame",
                CompanionApp::LightPad => "Open in LightPad",
            },
            _ => "Open",
        }
    }

    fn toggle_quicklook(&mut self) {
        if self.quicklook_is_wanted() {
            self.close_quicklook();
            return;
        }
        if matches!(
            self.active_tab().visible_location(),
            Location::ThisPc | Location::RecycleBin
        ) {
            return;
        }
        if let Some((is_dir, archive, inner)) = self.focused_archive_entry() {
            if is_dir {
                return;
            }
            let pw = self
                .archive_passwords
                .get(&archive.to_string_lossy().to_lowercase())
                .cloned();
            let tab_id = self.active_tab().tab_id;
            self.status_banner_notice = Some("Preparing Quick Look preview…".to_string());
            self.jobs.spawn_extract_archive_temp(
                tab_id,
                archive,
                vec![inner],
                pw,
                ArchiveTempIntent::QuickLook,
            );
            self.pending_sync.repaint_main = true;
            return;
        }
        let Some((is_dir, target)) = self.focused_row_target() else {
            return;
        };
        let label = self.quicklook_open_label(&target, is_dir);
        self.deferred_ui = Some(DeferredUiAction::OpenQuickLook {
            target,
            is_dir,
            label,
        });
    }

    /// The password that was entered while something else still ran into the missing one. An empty
    /// one counts as none, or the same question would come back without end.
    fn password_entered_since(&self, archive: &WidePath, wrong_prev: bool) -> Option<String> {
        self.archive_passwords
            .get(&archive.to_string_lossy().to_lowercase())
            .filter(|password| !wrong_prev && !password.is_empty())
            .cloned()
    }

    /// Whether Quick Look is open or about to open.
    fn quicklook_is_wanted(&self) -> bool {
        self.quicklook.is_some()
            || self.jobs.archive_preview_pending()
            || matches!(
                self.deferred_ui,
                Some(DeferredUiAction::OpenQuickLook { .. })
            )
    }

    /// Shows why an item of an archive has no preview. Returns false if Quick Look is not open.
    fn quicklook_message(
        &self,
        intent: ArchiveTempIntent,
        inner_paths: &[String],
        msg: &str,
    ) -> bool {
        match (&self.quicklook, inner_paths) {
            (Some(ql), [inner]) if intent == ArchiveTempIntent::QuickLook => {
                ql.show_message(inner_leaf(inner), "No preview available", msg);
                true
            }
            _ => false,
        }
    }

    fn update_quicklook_for_focused(&mut self) {
        if !self.quicklook_is_wanted() {
            return;
        }
        if matches!(
            self.active_tab().visible_location(),
            Location::ThisPc | Location::RecycleBin
        ) {
            self.close_quicklook();
            return;
        }
        if let Some((is_dir, archive, inner)) = self.focused_archive_entry() {
            if is_dir {
                self.close_quicklook();
                return;
            }
            let pw = self
                .archive_passwords
                .get(&archive.to_string_lossy().to_lowercase())
                .cloned();
            let tab_id = self.active_tab().tab_id;
            self.drop_queued_quicklook();
            let name = inner_leaf(&inner).to_string();
            if self
                .jobs
                .request_archive_preview(tab_id, archive, inner, pw)
                && let Some(ref ql) = self.quicklook
            {
                ql.show_loading(&name);
            }
            return;
        }
        let Some((is_dir, target)) = self.focused_row_target() else {
            return;
        };
        let label = self.quicklook_open_label(&target, is_dir);
        if let Some(ref ql) = self.quicklook {
            ql.show_item(&target, is_dir, label);
        }
    }

    fn step_quicklook(&mut self, delta: isize) {
        let Some(ref view) = self.tabs[self.active_tab].committed else {
            return;
        };
        let total = view.ordered_indices.len();
        if total == 0 {
            return;
        }
        let cur = self.listview.focused_row().unwrap_or(0);
        let next = cur.checked_add_signed(delta).unwrap_or(0).min(total - 1);
        if next == cur && self.listview.focused_row().is_some() {
            return;
        }
        let Some(ei) = view.entry_index_at_row(next) else {
            return;
        };
        let key = view.snapshot.entry_key(ei);
        if let Some(ref mut v) = self.tabs[self.active_tab].committed {
            v.selected_keys.clear();
            v.selected_keys.insert(key.clone());
            v.focused_key = Some(key);
        }
        let plan = SelectionSyncPlan {
            select_all: false,
            selected_rows: vec![next],
            focused_row: Some(next),
            top_anchor_row: None,
            ensure_visible_row: Some(next),
        };
        self.pending_sync.lv_sync = Some(PendingLvSync {
            count: total,
            invalidate: false,
            reset_scroll: false,
            sort: None,
            selection: Some(plan),
        });
        self.refresh_chrome_only();
        self.update_quicklook_for_focused();
    }

    fn drop_queued_quicklook(&mut self) {
        if matches!(
            self.deferred_ui,
            Some(DeferredUiAction::OpenQuickLook { .. })
        ) {
            self.deferred_ui = None;
        }
    }

    fn close_quicklook(&mut self) {
        // Also what has not opened yet must stay closed.
        self.drop_queued_quicklook();
        if self.jobs.cancel_archive_preview() {
            self.status_banner_notice = None;
            self.pending_sync.repaint_main = true;
        }
        if let Some(ql) = self.quicklook.take() {
            self.pending_sync.close_quicklook = Some(ql);
            self.pending_sync.focus_target = Some(self.listview.hwnd);
        }
    }

    fn open_file_smart(&mut self, target: &WidePath, from_archive: bool) {
        if let Some(app) = default_open_companion(&file_ext_lower(target), from_archive)
            && self.is_companion_available(app)
        {
            let (mode, custom_path) = match app {
                CompanionApp::LightFrame => (
                    self.settings.lightframe_mode,
                    &self.settings.lightframe_custom_path,
                ),
                CompanionApp::LightPad => (
                    self.settings.lightpad_mode,
                    &self.settings.lightpad_custom_path,
                ),
            };
            if launch_companion(app, mode, custom_path, std::slice::from_ref(target)).is_ok() {
                return;
            }
        }
        self.deferred_ui = Some(DeferredUiAction::OpenFileViaShell(target.clone()));
    }

    fn open_selection_in_companion(&mut self, app: CompanionApp) {
        let selected_entries: Vec<(bool, WidePath)> = {
            let tab = self.active_tab();
            if tab.pending.is_none()
                && tab.error.is_none()
                && let Some(c) = tab.committed.as_ref()
                && matches!(c.location, Location::FsPath(_))
            {
                let mut out = Vec::new();
                for &entry_idx in &c.ordered_indices {
                    let idx = entry_idx as usize;
                    let key = c.snapshot.entry_key(idx);
                    if c.selected_keys.contains(&key) {
                        out.push((
                            c.snapshot.entries[idx].is_dir(),
                            c.snapshot.entry_full_path(idx),
                        ));
                    }
                }
                out
            } else {
                Vec::new()
            }
        };
        let targets: Vec<WidePath> = if !selected_entries.is_empty() {
            match app {
                CompanionApp::LightPad => {
                    // Never pass directories to LightPad; filter from committed snapshot (zero disk I/O).
                    let files: Vec<WidePath> = selected_entries
                        .into_iter()
                        .filter_map(|(is_dir, p)| if is_dir { None } else { Some(p) })
                        .collect();
                    if files.is_empty() {
                        return;
                    }
                    files
                }
                CompanionApp::LightFrame => {
                    let allowed: Vec<WidePath> = selected_entries
                        .into_iter()
                        .filter_map(|(_, p)| if is_drive_root(&p) { None } else { Some(p) })
                        .collect();
                    if allowed.is_empty() {
                        return;
                    }
                    allowed
                }
            }
        } else if let Some((is_dir, focused)) = self.focused_row_target() {
            if app == CompanionApp::LightPad && is_dir {
                return;
            }
            if app == CompanionApp::LightFrame && is_drive_root(&focused) {
                return;
            }
            vec![focused]
        } else if app == CompanionApp::LightFrame
            && let Some(dir) = self.active_tab().visible_location().as_fs_path().cloned()
            && is_lightframe_folder_allowed(&dir)
        {
            vec![dir]
        } else {
            return;
        };

        let (mode, custom) = match app {
            CompanionApp::LightPad => (
                self.settings.lightpad_mode,
                self.settings.lightpad_custom_path.clone(),
            ),
            CompanionApp::LightFrame => (
                self.settings.lightframe_mode,
                self.settings.lightframe_custom_path.clone(),
            ),
        };
        if let Err(err) = launch_companion(app, mode, &custom, &targets) {
            match app {
                CompanionApp::LightPad => self.lightpad_available = Some(false),
                CompanionApp::LightFrame => self.lightframe_available = Some(false),
            }
            self.deferred_ui = Some(DeferredUiAction::MessageInfo {
                title: format!("{} unavailable", app.display_name()),
                msg: format!(
                    "{err}\n\nYou can locate {} under More -> {} settings.",
                    app.display_name(),
                    app.display_name()
                ),
            });
        }
    }

    fn prepare_companion_menu(&mut self, app: CompanionApp) {
        let (mode, auto_id, choose_id, disable_id, kind) = match app {
            CompanionApp::LightPad => (
                self.settings.lightpad_mode,
                IDM_CMD_LP_AUTO,
                IDM_CMD_LP_CHOOSE,
                IDM_CMD_LP_DISABLE,
                PopupKind::LightPadConfig,
            ),
            CompanionApp::LightFrame => (
                self.settings.lightframe_mode,
                IDM_CMD_LF_AUTO,
                IDM_CMD_LF_CHOOSE,
                IDM_CMD_LF_DISABLE,
                PopupKind::LightFrameConfig,
            ),
        };
        let label = app.display_name();
        let items = vec![
            PopupMenuItem::new(auto_id, format!("Auto-detect {label}"))
                .checked(mode == EverythingMode::Auto)
                .into(),
            PopupMenuItem::new(choose_id, format!("Locate {label} executable…"))
                .glyph(0xE8B7)
                .checked(mode == EverythingMode::Custom)
                .into(),
            PopupMenuItem::new(disable_id, format!("Disable {label} integration"))
                .glyph(0xE711)
                .checked(mode == EverythingMode::Disabled)
                .into(),
        ];
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt,
            kind,
            pin_path: None,
        });
    }

    fn trigger_update_check(&mut self, manual: bool) {
        if self.checking_update || self.installing_update {
            return;
        }
        self.checking_update = true;
        if manual {
            self.status_banner_notice = Some("Checking for updates…".to_string());
            self.pending_sync.repaint_main = true;
        }
        let channel = self.settings.update_channel;
        let events = Arc::clone(&self.update_events);
        let hwnd_raw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let result = update::check_for_update(channel);
            if let Ok(mut q) = events.lock() {
                q.push_back(UpdateCheckEvent {
                    manual,
                    channel,
                    result,
                });
            }
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd_raw as *mut _)),
                    WM_APP_UPDATE_RESULT,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }

    fn start_update_install(&mut self, info: UpdateInfo) {
        if self.installing_update {
            return;
        }
        self.installing_update = true;
        self.status_banner_notice = Some("Downloading and verifying update…".to_string());
        self.layout_children();
        self.pending_sync.repaint_main = true;
        let events = Arc::clone(&self.install_events);
        let hwnd_raw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let result = update::install_update(&info);
            if let Ok(mut q) = events.lock() {
                q.push_back(result);
            }
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd_raw as *mut _)),
                    WM_APP_UPDATE_INSTALLED,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }

    fn handle_update_check_events(&mut self) {
        let items: Vec<UpdateCheckEvent> = self
            .update_events
            .lock()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default();
        for ev in items {
            self.checking_update = false;
            match ev.result {
                Ok(Some(info)) => {
                    self.status_banner_notice =
                        Some(format!("Update available: v{}", info.version));
                    self.available_update = Some(info.clone());
                    self.layout_children();
                    if ev.manual {
                        self.deferred_ui = Some(DeferredUiAction::ConfirmUpdate(info));
                    }
                }
                Ok(None) => {
                    self.available_update = None;
                    if ev.manual {
                        self.status_banner_notice = None;
                        self.deferred_ui = Some(DeferredUiAction::MessageInfo {
                            title: "LightCommander Updates".to_string(),
                            msg: format!(
                                "LightCommander v{} is up to date ({} channel).",
                                update::CURRENT_VERSION,
                                ev.channel.label()
                            ),
                        });
                    }
                    self.layout_children();
                }
                Err(err) => {
                    if ev.manual {
                        self.status_banner_notice = None;
                        self.deferred_ui = Some(DeferredUiAction::MessageError {
                            title: "LightCommander Updates".to_string(),
                            msg: format!("Couldn't check for updates.\n\n{err}"),
                        });
                    }
                }
            }
        }
        self.pending_sync.repaint_main = true;
    }

    fn handle_update_install_events(&mut self) -> Option<std::path::PathBuf> {
        let items: Vec<Result<PathBuf, String>> = self
            .install_events
            .lock()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default();
        for res in items {
            self.installing_update = false;
            match res {
                Ok(exe) => return Some(exe),
                Err(err) => {
                    self.status_banner_notice = None;
                    self.deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Update failed".to_string(),
                        msg: format!("Update failed.\n\n{err}"),
                    });
                }
            }
            self.layout_children();
            self.pending_sync.repaint_main = true;
        }
        None
    }

    fn open_properties(&mut self) {
        match self.active_tab().visible_location().clone() {
            Location::ThisPc => {
                if let Some((_, drive_path)) = self.focused_row_target() {
                    self.deferred_ui = Some(DeferredUiAction::ShowDriveProperties(drive_path));
                }
            }
            Location::RecycleBin => {
                let meta = self.focused_recycle_item_meta();
                if let Some(m) = meta {
                    self.deferred_ui = Some(DeferredUiAction::ShowRecycleItemProperties(m));
                } else {
                    self.deferred_ui = Some(DeferredUiAction::ShowRecycleBinProperties);
                }
            }
            Location::FsPath(cur_dir) => {
                if let Some(cap) = capture_selection(self.active_tab())
                    && cap.sources.len() > 1
                {
                    self.deferred_ui = Some(DeferredUiAction::ShowPropertiesMulti(cap.sources));
                    return;
                }
                let target = if let Some((_, t)) = self.focused_row_target() {
                    t
                } else {
                    cur_dir
                };
                if is_drive_root(&target) {
                    self.deferred_ui = Some(DeferredUiAction::ShowDriveProperties(target));
                } else {
                    self.deferred_ui = Some(DeferredUiAction::ShowProperties(target));
                }
            }
            Location::Archive { archive, .. } => {
                self.deferred_ui = Some(DeferredUiAction::ShowProperties(archive));
            }
        }
    }

    fn focused_recycle_item_meta(&self) -> Option<RecycleItemMeta> {
        let view = self.active_tab().committed.as_ref()?;
        let row = self
            .listview
            .focused_row()
            .or_else(|| view.selected_row_indices().first().copied())?;
        let ei = view.entry_index_at_row(row)?;
        view.snapshot.recycle_meta.as_ref()?.get(ei).cloned()
    }

    fn copy_as_path_text(&self) {
        let joined = match self.active_tab().visible_location() {
            Location::ThisPc => {
                let paths = capture_this_pc_selection(self.active_tab());
                if !paths.is_empty() {
                    paths
                        .iter()
                        .map(|p| format!("\"{}\"", p.to_string_lossy()))
                        .collect::<Vec<_>>()
                        .join("\r\n")
                } else if let Some((_, focused)) = self.focused_row_target() {
                    format!("\"{}\"", focused.to_string_lossy())
                } else {
                    return;
                }
            }
            Location::Archive { archive, inner } => {
                let selected_inner = self.collect_archive_inner_selection();
                if !selected_inner.is_empty() {
                    selected_inner
                        .iter()
                        .map(|rel| {
                            format!(
                                "\"{}\\{}\"",
                                archive.to_string_lossy(),
                                rel.replace('/', "\\")
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\r\n")
                } else if !inner.is_empty() {
                    format!(
                        "\"{}\\{}\"",
                        archive.to_string_lossy(),
                        inner.replace('/', "\\")
                    )
                } else {
                    format!("\"{}\"", archive.to_string_lossy())
                }
            }
            Location::FsPath(dir) => {
                if let Some(cap) = capture_selection(self.active_tab())
                    && !cap.sources.is_empty()
                {
                    cap.sources
                        .iter()
                        .map(|p| format!("\"{}\"", p.to_string_lossy()))
                        .collect::<Vec<_>>()
                        .join("\r\n")
                } else {
                    format!("\"{}\"", dir.to_string_lossy())
                }
            }
            Location::RecycleBin => return,
        };
        copy_unicode_text_to_clipboard(self.hwnd, &joined);
    }

    fn copy_names_text(&self) {
        let names: Vec<String> = if let Some(view) = self.active_tab().committed.as_ref() {
            let mut rows = view.selected_row_indices();
            if rows.is_empty()
                && let Some(r) = self.listview.focused_row()
            {
                rows.push(r);
            }
            rows.into_iter()
                .filter_map(|r| view.entry_index_at_row(r))
                .map(|ei| String::from_utf16_lossy(view.snapshot.name_slice(ei)))
                .collect()
        } else {
            Vec::new()
        };
        if !names.is_empty() {
            copy_unicode_text_to_clipboard(self.hwnd, &names.join("\r\n"));
        }
    }

    fn record_recent_destination(&mut self, dest: &WidePath) {
        self.recent_destinations
            .retain(|p| !eq_ignore_ascii_case_u16(p.as_slice(), dest.as_slice()));
        self.recent_destinations.push_front(dest.clone());
        while self.recent_destinations.len() > MAX_RECENT_DESTINATIONS {
            self.recent_destinations.pop_back();
        }
    }

    fn begin_picker_transfer(&mut self, is_move: bool) {
        let in_flight = self.in_flight_ops();
        let elig = CommandEligibility::compute_with_in_flight(
            self.active_tab(),
            has_clipboard_files(),
            &in_flight,
        );
        let allowed = if is_move {
            elig.can_move_to
        } else {
            elig.can_copy_to
        };
        if !allowed {
            return;
        }
        let Some(cap) = capture_conflict_free_selection(self.active_tab(), &in_flight, is_move)
        else {
            return;
        };
        let count = cap.sources.len();
        let captured = CapturedTransferSources {
            items: ChosenItems::read(cap.sources.clone()),
            sources: cap.sources,
        };
        let mode = if is_move {
            PickerDialogMode::MoveTo { count }
        } else {
            PickerDialogMode::CopyTo { count }
        };
        self.deferred_ui = Some(DeferredUiAction::ShowFolderPicker {
            mode,
            captured: Some(captured),
        });
    }

    fn reopen_closed_tab(&mut self) {
        let Some(rec) = self.closed_tabs.pop_back() else {
            return;
        };
        let target_loc = rec.location;
        let filter_txt = rec.filter_text;
        let focused_key = rec.focused_key;
        self.close_quicklook();
        let old_idx = self.active_tab;
        self.park_tab_in_inactive_cache(old_idx);

        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let mut tab = TabState::new(id, target_loc.clone(), rec.sort, self.settings.show_hidden);
        tab.saved_filter = filter_txt.clone();
        tab.saved_focused_key = focused_key.clone();
        self.tabs.push(tab);
        let new_idx = self.tabs.len() - 1;
        self.active_tab = new_idx;
        self.suppress_edit_change = true;
        set_window_text_str(self.edit_filter, &filter_txt);
        self.suppress_edit_change = false;
        self.set_address_editing(false);

        let refresh = InPlaceRefreshState {
            history_cursor: None,
            filter_text: filter_txt,
            sort: rec.sort,
            selected_keys: HashSet::new(),
            focused_key,
            top_anchor_key: None,
            keep_focused_visible: true,
        };
        self.start_navigation_inner(new_idx, target_loc, None, None, Some(refresh), true);
        self.reopened.insert(id, self.tabs[new_idx].nav_gen);
        self.pending_sync.focus_target = Some(self.listview.hwnd);
    }

    fn duplicate_active_tab(&mut self) {
        self.close_quicklook();
        self.apply_waiting_filter();
        self.read_active_list_state();
        let (loc, sort, filter_txt, show_hidden, focused_key, top_anchor_key, keep_focused_visible) = {
            let t = self.active_tab();
            if let Some(ref v) = t.committed {
                (
                    v.location.clone(),
                    v.sort,
                    v.filter_text.clone(),
                    v.show_hidden,
                    v.focused_key.clone(),
                    v.top_anchor_key.clone(),
                    v.keep_focused_visible,
                )
            } else {
                (
                    t.logical_location.clone(),
                    t.saved_sort,
                    t.saved_filter.clone(),
                    t.saved_show_hidden,
                    t.saved_focused_key.clone(),
                    t.saved_top_anchor_key.clone(),
                    t.saved_keep_focused_visible,
                )
            }
        };
        let old_idx = self.active_tab;
        self.park_tab_in_inactive_cache(old_idx);

        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let _ = show_hidden;
        let mut new_tab = TabState::new(id, loc.clone(), sort, self.settings.show_hidden);
        new_tab.saved_filter = filter_txt.clone();
        new_tab.saved_focused_key = focused_key.clone();
        new_tab.saved_top_anchor_key = top_anchor_key.clone();
        new_tab.saved_keep_focused_visible = keep_focused_visible;
        let insert_idx = old_idx + 1;
        self.tabs.insert(insert_idx, new_tab);
        self.active_tab = insert_idx;

        self.suppress_edit_change = true;
        set_window_text_str(self.edit_filter, &filter_txt);
        self.suppress_edit_change = false;
        self.set_address_editing(false);

        let refresh = InPlaceRefreshState {
            history_cursor: None,
            filter_text: filter_txt,
            sort,
            selected_keys: HashSet::new(),
            focused_key,
            top_anchor_key,
            keep_focused_visible,
        };
        self.start_navigation_inner(insert_idx, loc, None, None, Some(refresh), true);
        self.pending_sync.focus_target = Some(self.listview.hwnd);
    }

    fn remember_current_folder_sort(&mut self) {
        let Some(wp) = self.active_tab().visible_location().as_fs_path().cloned() else {
            return;
        };
        let sort = self
            .active_tab()
            .committed
            .as_ref()
            .map(|c| c.sort)
            .unwrap_or(self.active_tab().saved_sort);
        if sort.column == SortColumn::Folder {
            return;
        }
        if get_folder_sort(&self.settings, &wp) == Some(sort) {
            clear_folder_sort(&mut self.settings, &wp);
            self.status_banner_notice = Some(format!(
                "Cleared remembered sort for \"{}\".",
                wp.display_name()
            ));
        } else {
            set_folder_sort(&mut self.settings, &wp, sort);
            self.status_banner_notice =
                Some(format!("Remembered sort for \"{}\".", wp.display_name()));
        }
        self.dirty_settings.folder_sorts = true;
        self.request_settings_save();
        self.pending_sync.repaint_main = true;
    }

    fn reset_current_folder_sort(&mut self) {
        let Some(wp) = self.active_tab().visible_location().as_fs_path().cloned() else {
            return;
        };
        clear_folder_sort(&mut self.settings, &wp);
        self.dirty_settings.folder_sorts = true;
        self.request_settings_save();
        let def_sort = self.settings.default_sort;
        let tab = self.active_tab_mut();
        tab.saved_sort = def_sort;
        if let Some(ref mut view) = tab.committed
            && view.sort != def_sort
        {
            view.sort = def_sort;
            tab.view_rev += 1;
            let rev = tab.view_rev;
            let nav_gen = tab.nav_gen;
            let tid = tab.tab_id;
            let snap = Arc::clone(&view.snapshot);
            let query = if snap.is_recursive_search() {
                CompiledQuery::empty()
            } else {
                CompiledQuery::compile(&view.filter_text, tab.search_regex)
                    .unwrap_or_else(|_| CompiledQuery::empty())
            };
            let sh = view.show_hidden;
            let show_protected = self.settings.show_protected_system;
            let fsizes = self.folder_sizes.get(&tid).cloned().map(Arc::new);
            self.jobs.request_projection_with_context(
                tid,
                nav_gen,
                rev,
                snap,
                query,
                sh,
                show_protected,
                def_sort,
                fsizes,
                None,
            );
        }
        self.status_banner_notice = Some(format!(
            "Reset sort for \"{}\" to default.",
            wp.display_name()
        ));
        self.pending_sync.repaint_main = true;
    }

    fn copy_relative_path_text(&self) {
        let Some(base_dir) = self.active_tab().visible_location().as_fs_path().cloned() else {
            return;
        };
        let Some(cap) = capture_selection(self.active_tab()) else {
            return;
        };
        if cap.sources.is_empty() {
            return;
        }
        let lines: Vec<String> = cap
            .sources
            .iter()
            .map(|p| compute_relative_path(p, &base_dir))
            .collect();
        copy_unicode_text_to_clipboard(self.hwnd, &lines.join("\r\n"));
    }

    fn queue_open_terminal_here(&mut self) {
        if matches!(self.active_tab().visible_location(), Location::ThisPc) {
            if let Some((_, drive_path)) = self.focused_row_target() {
                self.deferred_ui = Some(DeferredUiAction::OpenTerminalHere(drive_path));
            }
            return;
        }
        let has_sel = self
            .active_tab()
            .committed
            .as_ref()
            .is_some_and(|c| !c.selected_keys.is_empty());
        let dir = if has_sel
            && self
                .active_tab()
                .committed
                .as_ref()
                .is_some_and(|c| c.selected_keys.len() == 1)
            && let Some((is_dir, item_path)) = self.focused_row_target()
        {
            if is_dir {
                item_path
            } else {
                item_path
                    .parent()
                    .or_else(|| self.active_tab().visible_location().as_fs_path().cloned())
                    .unwrap_or(item_path)
            }
        } else if let Some(cur_dir) = self.active_tab().visible_location().as_fs_path().cloned() {
            cur_dir
        } else {
            return;
        };
        self.deferred_ui = Some(DeferredUiAction::OpenTerminalHere(dir));
    }

    fn queue_open_with_dialog(&mut self) {
        if self.active_tab().visible_location().as_fs_path().is_none() {
            return;
        }
        if let Some((false, file_path)) = self.focused_row_target() {
            self.deferred_ui = Some(DeferredUiAction::OpenWithDialog(file_path));
        }
    }

    fn queue_show_in_explorer(&mut self) {
        if matches!(self.active_tab().visible_location(), Location::ThisPc) {
            if let Some((_, drive_path)) = self.focused_row_target() {
                self.deferred_ui = Some(DeferredUiAction::ShowInExplorer {
                    path: drive_path,
                    select_item: false,
                });
            }
            return;
        }
        if matches!(self.active_tab().visible_location(), Location::RecycleBin) {
            self.deferred_ui = Some(DeferredUiAction::OpenRecycleBinInExplorer);
            return;
        }
        if self.active_tab().visible_location().as_fs_path().is_none() {
            return;
        }
        let has_sel = self
            .active_tab()
            .committed
            .as_ref()
            .is_some_and(|c| !c.selected_keys.is_empty());
        if has_sel && let Some((_, item_path)) = self.focused_row_target() {
            self.deferred_ui = Some(DeferredUiAction::ShowInExplorer {
                path: item_path,
                select_item: true,
            });
        } else if let Some(cur_dir) = self.active_tab().visible_location().as_fs_path().cloned() {
            self.deferred_ui = Some(DeferredUiAction::ShowInExplorer {
                path: cur_dir,
                select_item: false,
            });
        }
    }

    fn should_show_scroll_top(&self) -> bool {
        if self.this_pc_intended_visible {
            return false;
        }
        let tab = self.active_tab();
        if tab.pending.as_ref().is_some_and(|p| p.show_overlay)
            || tab.error.as_ref().is_some_and(|e| !e.after_partial)
        {
            return false;
        }
        let total = tab
            .committed
            .as_ref()
            .map_or(0, |c| c.ordered_indices.len());
        self.listview.is_scrolled_down(total)
    }

    fn sync_scroll_top_pill(&mut self) -> bool {
        let show = self.should_show_scroll_top();
        if show != self.scroll_top_visible {
            self.scroll_top_visible = show;
            if !show && self.hover_target == Some(ChromeTarget::ScrollToTop) {
                self.hover_target = None;
            }
            self.refresh_chrome_only();
            return true;
        }
        false
    }

    fn scroll_active_list_to_top(&mut self) {
        if self.this_pc_intended_visible {
            self.this_pc_view.scroll_to_top();
        } else {
            self.listview.scroll_to_top();
        }
        if let Some(ref mut view) = self.tabs[self.active_tab].committed {
            view.top_anchor_key = view
                .entry_index_at_row(0)
                .map(|ei| view.snapshot.entry_key(ei));
            view.keep_focused_visible = false;
        }
        self.scroll_top_visible = false;
        if self.hover_target == Some(ChromeTarget::ScrollToTop) {
            self.hover_target = None;
        }
        self.pending_sync.focus_target = Some(self.active_list_hwnd());
        self.refresh_chrome_only();
        self.request_visible_thumbnails();
        self.request_visible_shell_props();
    }

    fn perform_restore_from_recycle(&mut self, all: bool) {
        let sources = if all {
            capture_all_recycle_items(self.active_tab())
        } else {
            capture_recycle_selection(self.active_tab())
        };
        if sources.is_empty() {
            return;
        }
        if self.in_flight_ops().blocks_recycle_items(&sources) {
            return;
        }
        let hwnd_main = self.hwnd;
        let ops = self.ensure_ops_sta();
        match ops.submit(WriteVerb::RestoreRecycle, sources, None, false, hwnd_main) {
            Ok(_) => {
                if let Some(ref tw) = self.transfer_win {
                    tw.set_queued_count(ops.queued_count());
                }
                self.refresh_chrome_only();
                unsafe {
                    SetTimer(Some(hwnd_main), IDT_TRANSFER_SHOW, 180, None);
                }
            }
            Err(e) => {
                self.deferred_ui = Some(DeferredUiAction::MessageError {
                    title: "Restore from Recycle Bin".to_string(),
                    msg: e.message(),
                });
            }
        }
    }

    fn perform_delete_from_recycle(&mut self) {
        let elig = self.active_eligibility(has_clipboard_files());
        if !elig.can_delete {
            return;
        }
        let sources = capture_recycle_selection(self.active_tab());
        if sources.is_empty() || self.in_flight_ops().blocks_recycle_items(&sources) {
            return;
        }
        self.deferred_ui = Some(DeferredUiAction::ConfirmDeleteFromRecycle { sources });
    }

    fn perform_empty_recycle_bin(&mut self) {
        if self.in_flight_ops().blocks_recycle_bin_empty() {
            return;
        }
        let completed_view = self.tabs.iter().find_map(|t| {
            t.committed
                .as_ref()
                .filter(|v| matches!(v.location, Location::RecycleBin) && !v.is_streaming)
        });
        let summary = if let Some(view) = completed_view {
            if view.snapshot.entries.is_empty() {
                self.status_banner_notice = Some("Recycle Bin is already empty.".to_string());
                self.refresh_chrome_only();
                return;
            }
            let item_count = view.snapshot.entries.len() as u64;
            let total_bytes: u64 = view.snapshot.entries.iter().map(|e| e.size).sum();
            Some((item_count, total_bytes))
        } else {
            None
        };
        self.deferred_ui = Some(DeferredUiAction::ConfirmEmptyRecycleBin { summary });
    }

    fn show_last_transfer_files(&mut self) {
        let Some((dest_dir, keys)) = self.last_transfer_reveal.take() else {
            return;
        };
        self.status_action_label = None;
        self.refresh_chrome_only();
        self.reveal_transfer_targets(dest_dir, keys);
    }

    fn reveal_transfer_targets(&mut self, dest_dir: WidePath, keys: Vec<EntryKey>) {
        if !self.finish_inline_edit() {
            return;
        }
        let target_loc = Location::FsPath(dest_dir.clone());
        let key_set: HashSet<EntryKey> = keys.iter().cloned().collect();
        let focus_key = keys.first().cloned();

        let existing_idx = self.tabs.iter().position(|t| {
            t.visible_location()
                .as_fs_path()
                .is_some_and(|p| eq_ignore_ascii_case_u16(p.as_slice(), dest_dir.as_slice()))
        });

        if let Some(tab_idx) = existing_idx {
            if tab_idx != self.active_tab {
                self.switch_to_tab(tab_idx);
            }
            if !self.tabs[tab_idx].saved_filter.is_empty() {
                self.suppress_edit_change = true;
                set_window_text_str(self.edit_filter, "");
                self.suppress_edit_change = false;
                self.tabs[tab_idx].saved_filter.clear();
            }
            if self.tabs[tab_idx].pending.is_some() {
                if let Some(ref mut refresh) = self.tabs[tab_idx].pending_refresh {
                    refresh.filter_text.clear();
                    refresh.selected_keys = key_set;
                    refresh.focused_key = focus_key;
                    refresh.top_anchor_key = None;
                    refresh.keep_focused_visible = true;
                }
                return;
            }
            // Search results are not the folder's list, even if they contain the files.
            let all_present = self.tabs[tab_idx]
                .committed
                .as_ref()
                .filter(|v| !v.snapshot.is_recursive_search())
                .is_some_and(|v| v.snapshot.contains_all(&key_set));
            let tab = &mut self.tabs[tab_idx];
            if all_present && let Some(ref mut view) = tab.committed {
                if !view.filter_text.is_empty() {
                    let (ordered_indices, stats) = build_projection_query(
                        &view.snapshot,
                        &CompiledQuery::empty(),
                        view.show_hidden,
                        self.settings.show_protected_system,
                        view.sort,
                    );
                    view.filter_text.clear();
                    view.ordered_indices = ordered_indices;
                    view.stats = stats;
                    // A projection still running is for the old filter.
                    tab.view_rev += 1;
                    self.proj_pending = false;
                }
                view.selected_keys = key_set;
                view.focused_key = focus_key;
                view.top_anchor_key = None;
                view.keep_focused_visible = true;
                self.sync_active_view_to_listview(true, false);
                self.refresh_chrome_and_overlays();
                self.pending_sync.focus_target = Some(self.listview.hwnd);
            } else {
                let sort = self.tabs[tab_idx]
                    .committed
                    .as_ref()
                    .map(|v| v.sort)
                    .filter(|sort| sort.column != SortColumn::Folder)
                    .unwrap_or(self.tabs[tab_idx].saved_sort);
                let refresh = InPlaceRefreshState {
                    history_cursor: self.tabs[tab_idx].history_cursor,
                    filter_text: String::new(),
                    sort,
                    selected_keys: key_set,
                    focused_key: focus_key,
                    top_anchor_key: None,
                    keep_focused_visible: true,
                };
                self.start_reveal_refresh(refresh, false);
                self.pending_sync.focus_target = Some(self.listview.hwnd);
            }
        } else {
            self.close_quicklook();
            let old_idx = self.active_tab;
            self.park_tab_in_inactive_cache(old_idx);
            let eff_sort =
                get_folder_sort(&self.settings, &dest_dir).unwrap_or(self.settings.default_sort);
            let id = self.next_tab_id;
            self.next_tab_id += 1;
            let mut tab =
                TabState::new(id, target_loc.clone(), eff_sort, self.settings.show_hidden);
            tab.saved_focused_key = focus_key.clone();
            tab.saved_top_anchor_key = None;
            tab.saved_keep_focused_visible = true;
            self.tabs.push(tab);
            let new_idx = self.tabs.len() - 1;
            self.active_tab = new_idx;
            self.suppress_edit_change = true;
            set_window_text_str(self.edit_filter, "");
            self.suppress_edit_change = false;
            self.set_address_editing(false);
            let refresh = InPlaceRefreshState {
                history_cursor: None,
                filter_text: String::new(),
                sort: eff_sort,
                selected_keys: key_set,
                focused_key: focus_key,
                top_anchor_key: None,
                keep_focused_visible: true,
            };
            self.start_navigation_inner(new_idx, target_loc, None, None, Some(refresh), true);
            self.pending_sync.focus_target = Some(self.listview.hwnd);
        }
    }

    fn build_picker_session_data(
        &self,
        exclude_this_pc: bool,
    ) -> (Option<Location>, Vec<PickerCandidate>, HashSet<String>) {
        let current_loc = self.active_tab().visible_location().clone();
        let recent_locs: Vec<Location> = self
            .recent_destinations
            .iter()
            .cloned()
            .map(Location::FsPath)
            .collect();
        let mut candidates = build_candidates(
            &self.tabs,
            &self.settings.pins,
            Some(&current_loc),
            &recent_locs,
        );
        let mut seen_keys: HashSet<String> = candidates
            .iter()
            .map(|c| c.location.edit_string().to_lowercase())
            .collect();
        let mut child_dir_keys = HashSet::new();
        let base_view_for_picker = self
            .active_tab()
            .saved_base_view
            .as_ref()
            .or(self.active_tab().committed.as_ref());
        if let Some(view) = base_view_for_picker
            && !view.snapshot.is_recursive_search()
            && !matches!(view.location, Location::RecycleBin)
        {
            for ei in 0..view.snapshot.entries.len() {
                let rec = &view.snapshot.entries[ei];
                if !rec.is_dir() {
                    continue;
                }
                if !is_entry_visible(
                    rec.attrs,
                    view.show_hidden,
                    self.settings.show_protected_system,
                ) {
                    continue;
                }
                let name_u16 = view.snapshot.name_slice(ei);
                let loc = match &view.location {
                    Location::ThisPc => Location::FsPath(WidePath::from_slice(name_u16)),
                    Location::RecycleBin | Location::Archive { .. } => continue,
                    Location::FsPath(_) => Location::FsPath(view.snapshot.entry_full_path(ei)),
                };
                let key = loc.edit_string().to_lowercase();
                child_dir_keys.insert(key.clone());
                if seen_keys.insert(key) {
                    candidates.push(PickerCandidate {
                        label: loc.title_name(),
                        detail: loc.edit_string(),
                        location: loc,
                        source: PickerSourceKind::Parent,
                        tab_index: None,
                        score: 12,
                    });
                }
            }
        }
        if exclude_this_pc {
            candidates.retain(|c| {
                !matches!(
                    c.location,
                    Location::ThisPc | Location::RecycleBin | Location::Archive { .. }
                )
            });
        } else if seen_keys.insert("recycle bin".to_string()) {
            candidates.push(PickerCandidate {
                label: "Recycle Bin".to_string(),
                detail: "Recycle Bin".to_string(),
                location: Location::RecycleBin,
                source: PickerSourceKind::Recent,
                tab_index: None,
                score: 5,
            });
        }
        (Some(current_loc), candidates, child_dir_keys)
    }

    fn activate_chrome_target(&mut self, target: &ChromeTarget) {
        if !self.finish_inline_edit() {
            return;
        }
        match target {
            ChromeTarget::Tab(idx) => self.switch_to_tab(*idx),
            ChromeTarget::TabClose(idx) => self.close_tab(*idx),
            ChromeTarget::TabOverflow => self.prepare_tab_overflow_menu(),
            ChromeTarget::BreadcrumbSegment(loc) => {
                self.start_navigation(self.active_tab, loc.clone(), None, None);
            }
            ChromeTarget::BreadcrumbElided => self.prepare_elided_breadcrumbs_menu(),
            ChromeTarget::BreadcrumbEmptySpace => self.set_address_editing(true),
            ChromeTarget::StatusAction => self.execute_command(Command::ShowLastTransferFiles),
            ChromeTarget::NarrowSearchToggle => {
                self.narrow_filter_swapped = true;
                self.address_editing = false;
                self.layout_children();
                self.pending_sync.focus_target = Some(self.edit_filter);
            }
            ChromeTarget::CmdDelete => {
                let cmd = if is_key_down(VK_SHIFT.0 as i32) {
                    Command::DeletePermanent
                } else {
                    Command::DeleteRecycle
                };
                self.execute_command(cmd);
            }
            other => {
                if let Some(cmd) = ChromeLayout::target_command(other) {
                    self.execute_command(cmd);
                }
            }
        }
    }

    fn prepare_elided_breadcrumbs_menu(&mut self) {
        if self.chrome.elided_locations.is_empty() {
            return;
        }
        let items: Vec<PopupMenuEntry> = self
            .chrome
            .elided_locations
            .iter()
            .enumerate()
            .map(|(i, (label, _))| {
                PopupMenuItem::new(IDM_BASE_ELIDED + i as u32, label)
                    .glyph(0xE8B7)
                    .into()
            })
            .collect();
        let pt = client_pt_to_screen(
            self.hwnd,
            self.chrome.breadcrumb_box.left,
            self.chrome.breadcrumb_box.bottom,
        );
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt,
            kind: PopupKind::Elided,
            pin_path: None,
        });
    }

    fn prepare_tab_overflow_menu(&mut self) {
        let items: Vec<PopupMenuEntry> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let label = format!(
                    "{} — {}",
                    t.visible_location().title_name(),
                    t.visible_location().edit_string()
                );
                PopupMenuItem::new(IDM_BASE_TAB + i as u32, label)
                    .glyph(0xE8B7)
                    .checked(i == self.active_tab)
                    .into()
            })
            .collect();
        let rect = self.chrome.tab_overflow_rect.unwrap_or_default();
        let pt = client_pt_to_screen(self.hwnd, rect.left, rect.bottom);
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt,
            kind: PopupKind::TabOverflow,
            pin_path: None,
        });
    }

    fn prepare_sort_menu(&mut self) {
        let sort = self
            .active_tab()
            .committed
            .as_ref()
            .map(|c| c.sort)
            .unwrap_or(self.settings.default_sort);
        let fs_path = self.active_tab().visible_location().as_fs_path().cloned();
        let has_fs = fs_path.is_some();
        let is_remembered = fs_path
            .as_ref()
            .is_some_and(|wp| get_folder_sort(&self.settings, wp).is_some());
        let is_recursive = self.active_tab().is_showing_search_results();
        let active_cols = self.settings.effective_details_columns();
        let has_created = active_cols
            .iter()
            .any(|c| c.eq_ignore_ascii_case(COL_DATE_CREATED));
        let has_accessed = active_cols
            .iter()
            .any(|c| c.eq_ignore_ascii_case(COL_DATE_ACCESSED));
        let has_attrs = active_cols
            .iter()
            .any(|c| c.eq_ignore_ascii_case(COL_ATTRIBUTES));
        let has_ext = active_cols
            .iter()
            .any(|c| c.eq_ignore_ascii_case(COL_EXTENSION));
        let mut items = vec![
            PopupMenuItem::new(IDM_SORT_NAME, "Name")
                .checked(sort.column == SortColumn::Name)
                .into(),
            PopupMenuItem::new(IDM_SORT_DATE, "Date modified")
                .checked(sort.column == SortColumn::DateModified)
                .into(),
            PopupMenuItem::new(IDM_SORT_TYPE, "Type")
                .checked(sort.column == SortColumn::Type)
                .into(),
            PopupMenuItem::new(IDM_SORT_SIZE, "Size")
                .checked(sort.column == SortColumn::Size)
                .into(),
        ];
        if has_created {
            items.push(
                PopupMenuItem::new(IDM_SORT_CREATED, "Date created")
                    .checked(sort.column == SortColumn::DateCreated)
                    .into(),
            );
        }
        if has_accessed {
            items.push(
                PopupMenuItem::new(IDM_SORT_ACCESSED, "Date accessed")
                    .checked(sort.column == SortColumn::DateAccessed)
                    .into(),
            );
        }
        if has_attrs {
            items.push(
                PopupMenuItem::new(IDM_SORT_ATTRS, "Attributes")
                    .checked(sort.column == SortColumn::Attributes)
                    .into(),
            );
        }
        if has_ext {
            items.push(
                PopupMenuItem::new(IDM_SORT_EXT, "File extension")
                    .checked(sort.column == SortColumn::Extension)
                    .into(),
            );
        }
        if is_recursive {
            items.push(
                PopupMenuItem::new(IDM_SORT_FOLDER, "Folder")
                    .checked(sort.column == SortColumn::Folder)
                    .into(),
            );
        }
        items.extend([
            PopupMenuEntry::separator(),
            PopupMenuItem::new(IDM_SORT_ASC, "Ascending")
                .checked(sort.direction == SortDirection::Ascending)
                .into(),
            PopupMenuItem::new(IDM_SORT_DESC, "Descending")
                .checked(sort.direction == SortDirection::Descending)
                .into(),
            PopupMenuEntry::separator(),
            PopupMenuItem::new(IDM_SORT_REMEMBER, "Remember sort for this folder")
                .checked(is_remembered)
                .enabled(has_fs && sort.column != SortColumn::Folder)
                .into(),
            PopupMenuItem::new(IDM_SORT_RESET, "Reset folder sort to default")
                .enabled(has_fs && is_remembered)
                .into(),
        ]);
        let pt = button_menu_pt(self.hwnd, &self.chrome, ChromeTarget::CmdSort);
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt,
            kind: PopupKind::Sort,
            pin_path: None,
        });
    }

    fn set_sort_direction(&mut self, dir: SortDirection) {
        let fs_path = self.active_tab().visible_location().as_fs_path().cloned();
        let mut applied_sort = None;
        {
            let tab = self.active_tab_mut();
            if let Some(ref mut view) = tab.committed
                && view.sort.direction != dir
            {
                view.sort.direction = dir;
                let sort = view.sort;
                if sort.column != SortColumn::Folder {
                    tab.saved_sort = sort;
                }
                tab.view_rev += 1;
                let rev = tab.view_rev;
                let nav_gen = tab.nav_gen;
                let tid = tab.tab_id;
                let snap = Arc::clone(&view.snapshot);
                let query = if snap.is_recursive_search() {
                    CompiledQuery::empty()
                } else {
                    CompiledQuery::compile(&view.filter_text, tab.search_regex)
                        .unwrap_or_else(|_| CompiledQuery::empty())
                };
                let sh = view.show_hidden;
                let show_protected = self.settings.show_protected_system;
                let fsizes = self.folder_sizes.get(&tid).cloned().map(Arc::new);
                applied_sort = Some(sort);
                self.jobs.request_projection_with_context(
                    tid,
                    nav_gen,
                    rev,
                    snap,
                    query,
                    sh,
                    show_protected,
                    sort,
                    fsizes,
                    None,
                );
            }
        }
        if let Some(sort) = applied_sort {
            self.save_chosen_sort(fs_path.as_ref(), sort);
        }
    }

    /// Saves a sort that the user chose: for the shown folder if it has its own, else as the
    /// default. The Recycle Bin always opens with the latest deletions first, so a sort there
    /// lasts only as long as the view and says nothing about folders.
    fn save_chosen_sort(&mut self, fs_path: Option<&WidePath>, sort: SortSpec) {
        if sort.column == SortColumn::Folder
            || matches!(self.active_tab().visible_location(), Location::RecycleBin)
        {
            return;
        }
        if let Some(wp) = fs_path
            && get_folder_sort(&self.settings, wp).is_some()
        {
            set_folder_sort(&mut self.settings, wp, sort);
            self.dirty_settings.folder_sorts = true;
        } else {
            self.settings.default_sort = sort;
            self.dirty_settings.default_sort = true;
        }
        self.request_settings_save();
    }

    fn view_mode_menu_items(&self) -> Vec<PopupMenuEntry> {
        let mode = self.settings.view_mode;
        vec![
            PopupMenuItem::new(IDM_VIEW_DETAILS, "Details")
                .checked(mode == FolderViewMode::Detailed)
                .into(),
            PopupMenuItem::new(IDM_VIEW_LIST, "List")
                .checked(mode == FolderViewMode::List)
                .into(),
            PopupMenuItem::new(IDM_VIEW_SMALL, "Small icons")
                .checked(mode == FolderViewMode::SmallIcons)
                .into(),
            PopupMenuItem::new(IDM_VIEW_THUMBS, "Thumbnails")
                .checked(mode == FolderViewMode::Thumbnails)
                .into(),
            PopupMenuEntry::separator(),
        ]
    }

    fn build_sort_submenu(&self, is_recycle_bin: bool) -> PopupMenuEntry {
        let sort = self
            .active_tab()
            .committed
            .as_ref()
            .map(|c| c.sort)
            .unwrap_or(self.settings.default_sort);
        let is_recursive = self.active_tab().is_showing_search_results();
        let active_cols = self.settings.effective_details_columns();
        let mut children: Vec<PopupMenuEntry> = vec![
            PopupMenuItem::new(IDM_SORT_NAME, "Name")
                .checked(sort.column == SortColumn::Name)
                .into(),
            PopupMenuItem::new(
                IDM_SORT_DATE,
                if is_recycle_bin {
                    "Date deleted"
                } else {
                    "Date modified"
                },
            )
            .checked(sort.column == SortColumn::DateModified)
            .into(),
            PopupMenuItem::new(IDM_SORT_TYPE, "Type")
                .checked(sort.column == SortColumn::Type)
                .into(),
            PopupMenuItem::new(IDM_SORT_SIZE, "Size")
                .checked(sort.column == SortColumn::Size)
                .into(),
        ];
        if active_cols
            .iter()
            .any(|c| c.eq_ignore_ascii_case(COL_DATE_CREATED))
        {
            children.push(
                PopupMenuItem::new(IDM_SORT_CREATED, "Date created")
                    .checked(sort.column == SortColumn::DateCreated)
                    .into(),
            );
        }
        if active_cols
            .iter()
            .any(|c| c.eq_ignore_ascii_case(COL_DATE_ACCESSED))
        {
            children.push(
                PopupMenuItem::new(IDM_SORT_ACCESSED, "Date accessed")
                    .checked(sort.column == SortColumn::DateAccessed)
                    .into(),
            );
        }
        if active_cols
            .iter()
            .any(|c| c.eq_ignore_ascii_case(COL_ATTRIBUTES))
        {
            children.push(
                PopupMenuItem::new(IDM_SORT_ATTRS, "Attributes")
                    .checked(sort.column == SortColumn::Attributes)
                    .into(),
            );
        }
        if active_cols
            .iter()
            .any(|c| c.eq_ignore_ascii_case(COL_EXTENSION))
        {
            children.push(
                PopupMenuItem::new(IDM_SORT_EXT, "File extension")
                    .checked(sort.column == SortColumn::Extension)
                    .into(),
            );
        }
        if is_recursive || is_recycle_bin {
            children.push(
                PopupMenuItem::new(
                    IDM_SORT_FOLDER,
                    if is_recycle_bin {
                        "Original location"
                    } else {
                        "Folder"
                    },
                )
                .checked(sort.column == SortColumn::Folder)
                .into(),
            );
        }
        children.extend([
            PopupMenuEntry::separator(),
            PopupMenuItem::new(IDM_SORT_ASC, "Ascending")
                .checked(sort.direction == SortDirection::Ascending)
                .into(),
            PopupMenuItem::new(IDM_SORT_DESC, "Descending")
                .checked(sort.direction == SortDirection::Descending)
                .into(),
        ]);
        PopupSubmenu::new("Sort by", children).glyph(0xE8CB).into()
    }

    fn build_view_submenu(&self, include_visibility: bool) -> PopupMenuEntry {
        let mut children = self.view_mode_menu_items();
        children.push(
            PopupMenuItem::new(IDM_VIEW_COMPACT, "Compact rows")
                .checked(self.settings.compact_rows)
                .into(),
        );
        if include_visibility {
            children.push(PopupMenuEntry::separator());
            children.push(
                PopupMenuItem::new(IDM_VIEW_HIDDEN, "Show hidden items\tCtrl+H")
                    .checked(self.settings.show_hidden)
                    .into(),
            );
            children.push(
                PopupMenuItem::new(IDM_VIEW_PROTECTED_OS, "Show protected OS files")
                    .checked(self.settings.show_protected_system)
                    .into(),
            );
        }
        PopupSubmenu::new("View", children).glyph(0xE8A9).into()
    }

    fn prepare_view_menu(&mut self) {
        let sort = self
            .active_tab()
            .committed
            .as_ref()
            .map(|c| c.sort)
            .unwrap_or(self.settings.default_sort);
        let fs_path = self.active_tab().visible_location().as_fs_path().cloned();
        let has_fs = fs_path.is_some();
        let is_remembered = fs_path
            .as_ref()
            .is_some_and(|wp| get_folder_sort(&self.settings, wp).is_some());
        let mut items = self.view_mode_menu_items();
        items.extend([
            PopupMenuItem::new(IDM_VIEW_NAVPANE, "Navigation pane\tAlt+N")
                .checked(self.settings.nav_pane_visible)
                .into(),
            PopupMenuItem::new(IDM_VIEW_SYNC_TREE, "Sync tree to current folder")
                .checked(self.settings.sync_tree_to_folder)
                .into(),
            PopupMenuItem::new(IDM_VIEW_HIDDEN, "Show hidden items\tCtrl+H")
                .checked(self.settings.show_hidden)
                .into(),
            PopupMenuItem::new(IDM_VIEW_PROTECTED_OS, "Show protected OS files")
                .checked(self.settings.show_protected_system)
                .into(),
            PopupMenuItem::new(IDM_VIEW_COMPACT, "Compact rows")
                .checked(self.settings.compact_rows)
                .into(),
        ]);
        if has_fs && sort.column != SortColumn::Folder {
            items.push(PopupMenuEntry::separator());
            items.push(
                PopupMenuItem::new(IDM_SORT_REMEMBER, "Remember sort for this folder")
                    .checked(is_remembered)
                    .into(),
            );
            if is_remembered {
                items.push(
                    PopupMenuItem::new(IDM_SORT_RESET, "Reset folder sort to default").into(),
                );
            }
        }
        let pt = button_menu_pt(self.hwnd, &self.chrome, ChromeTarget::CmdView);
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt,
            kind: PopupKind::View,
            pin_path: None,
        });
    }

    fn prepare_filter_menu(&mut self) {
        let elig = self.active_eligibility(has_clipboard_files());
        let can_ev = elig.can_open_in_everything && self.is_everything_available();
        let has_filter = !self.active_tab().saved_filter.is_empty();
        let search_subfolders = self.active_tab().search_subfolders;
        let search_regex = self.active_tab().search_regex;
        let ev_enabled = self.settings.everything_mode != EverythingMode::Disabled;
        let use_ev_index = self.settings.search_use_everything_index && ev_enabled;
        let ev_icon = if can_ev { self.everything_icon() } else { None };
        let mut items = vec![
            PopupMenuItem::new(IDM_FILTER_SUBFOLDERS, "Include subfolders\tAlt+S")
                .checked(search_subfolders)
                .into(),
            PopupMenuItem::new(IDM_FILTER_REGEX, "Use regular expressions\tAlt+R")
                .checked(search_regex)
                .into(),
        ];
        if ev_enabled {
            items.push(
                PopupMenuItem::new(IDM_FILTER_EVERYTHING_IDX, "Use Everything index")
                    .checked(use_ev_index)
                    .into(),
            );
        }
        if can_ev {
            items.push(PopupMenuEntry::separator());
            items.push(
                PopupMenuItem::new(
                    IDM_CMD_EVERYTHING,
                    "Open this folder in Everything\tCtrl+Shift+F",
                )
                .app_icon(ev_icon, 0xE721)
                .into(),
            );
        }
        if has_filter {
            items.push(PopupMenuEntry::separator());
            items.push(
                PopupMenuItem::new(IDM_CMD_CLEAR_FILTER, "Clear filter\tEsc")
                    .glyph(0xE711)
                    .into(),
            );
        }
        let r = self
            .chrome
            .filter_menu_rect
            .unwrap_or(self.chrome.filter_box);
        let pt = client_pt_to_screen(self.hwnd, r.left, r.bottom);
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt,
            kind: PopupKind::Filter,
            pin_path: None,
        });
    }

    fn prepare_more_menu(&mut self) {
        let elig = self.active_eligibility(has_clipboard_files());
        let ov = self.chrome.overflow.clone();
        let is_pinned = self
            .active_tab()
            .visible_location()
            .as_fs_path()
            .is_some_and(|wp| {
                let s = wp.to_string_lossy();
                self.settings
                    .pins
                    .iter()
                    .any(|p| p.path.eq_ignore_ascii_case(&s))
            });
        let has_fs = self.active_tab().visible_location().as_fs_path().is_some();
        let ev_avail = self.is_everything_available();
        let ev_icon = if has_fs && ev_avail {
            self.everything_icon()
        } else {
            None
        };
        let lp_icon = self.companion_icon(CompanionApp::LightPad);
        let lf_icon = self.companion_icon(CompanionApp::LightFrame);

        let mut items = Vec::new();
        if ov.refresh_in_more && elig.can_refresh {
            items.push(
                PopupMenuItem::new(IDM_CMD_REFRESH, "Refresh\tF5")
                    .glyph(0xE72C)
                    .into(),
            );
        }
        if ov.forward_in_more && elig.can_forward {
            items.push(
                PopupMenuItem::new(IDM_CMD_FORWARD, "Forward\tAlt+Right")
                    .glyph(0xE72A)
                    .into(),
            );
        }
        if ov.sort_in_more {
            items.push(self.build_sort_submenu(matches!(
                self.active_tab().visible_location(),
                Location::RecycleBin
            )));
        }
        if ov.view_in_more {
            items.push(self.build_view_submenu(true));
        }
        if ov.rename_in_more && elig.can_rename {
            items.push(
                PopupMenuItem::new(IDM_CMD_RENAME, "Rename\tF2")
                    .glyph(0xE8AC)
                    .into(),
            );
        }
        if ov.delete_in_more && elig.can_delete {
            items.push(
                PopupMenuItem::new(IDM_CMD_DELETE, "Delete\tDel")
                    .glyph(0xE74D)
                    .tone(MenuTone::Danger)
                    .into(),
            );
        }
        if ov.cut_in_more && elig.can_cut {
            items.push(
                PopupMenuItem::new(IDM_CMD_CUT, "Cut\tCtrl+X")
                    .glyph(0xE8C6)
                    .into(),
            );
        }
        if ov.copy_in_more && elig.can_copy {
            items.push(
                PopupMenuItem::new(IDM_CMD_COPY, "Copy\tCtrl+C")
                    .glyph(0xE8C8)
                    .into(),
            );
        }
        if ov.paste_in_more && has_fs {
            items.push(
                PopupMenuItem::new(IDM_CMD_PASTE, "Paste\tCtrl+V")
                    .glyph(0xE77F)
                    .enabled(elig.can_paste)
                    .into(),
            );
        }
        items.push(PopupMenuEntry::separator());
        if let Some(undo_lbl) = self.undo_stack.peek_undo_label() {
            items.push(
                PopupMenuItem::new(IDM_CMD_UNDO, format!("Undo {undo_lbl}\tCtrl+Z"))
                    .glyph(0xE7A7)
                    .into(),
            );
        }
        if let Some(redo_lbl) = self.undo_stack.peek_redo_label() {
            items.push(
                PopupMenuItem::new(IDM_CMD_REDO, format!("Redo {redo_lbl}\tCtrl+Y"))
                    .glyph(0xE7A6)
                    .into(),
            );
        }
        if elig.can_copy_as_path {
            items.push(
                PopupMenuItem::new(IDM_CMD_COPYPATH, "Copy as path\tCtrl+Shift+C")
                    .glyph(0xE71B)
                    .into(),
            );
        }
        if has_fs {
            items.push(
                if is_pinned {
                    PopupMenuItem::new(IDM_CMD_PIN, "Unpin current folder").glyph(0xE77A)
                } else {
                    PopupMenuItem::new(IDM_CMD_PIN, "Pin current folder")
                        .glyph(0xE718)
                        .tone(MenuTone::Warm)
                }
                .into(),
            );
            items.push(
                PopupMenuItem::new(
                    IDM_CMD_FOLDER_SIZES,
                    "Calculate folder sizes\tAlt+Shift+Enter",
                )
                .glyph(0xE9F9)
                .into(),
            );
            items.push(
                PopupMenuItem::new(IDM_CMD_SELECT_PATTERN, "Select by pattern…\tNum +")
                    .glyph(0xE762)
                    .into(),
            );
            items.push(
                PopupMenuItem::new(IDM_CMD_INVERT_SEL, "Invert selection\tCtrl+Shift+I")
                    .glyph(0xE8B3)
                    .into(),
            );
        }
        if elig.can_properties {
            items.push(
                PopupMenuItem::new(IDM_CMD_PROPS, "Properties\tAlt+Enter")
                    .glyph(0xE946)
                    .into(),
            );
        }
        items.push(PopupMenuEntry::separator());
        if has_fs && ev_avail {
            items.push(
                PopupMenuItem::new(
                    IDM_CMD_EVERYTHING,
                    "Open folder in Everything\tCtrl+Shift+F",
                )
                .app_icon(ev_icon, 0xE721)
                .into(),
            );
        }
        items.push(
            PopupMenuItem::new(IDM_CMD_EV_CHOOSE, "Everything settings…")
                .glyph(0xE713)
                .into(),
        );
        items.push(
            PopupMenuItem::new(IDM_CMD_LP_CONFIG, "LightPad settings…")
                .app_icon(lp_icon, 0xE713)
                .into(),
        );
        items.push(
            PopupMenuItem::new(IDM_CMD_LF_CONFIG, "LightFrame settings…")
                .app_icon(lf_icon, 0xE713)
                .into(),
        );
        items.push(PopupMenuEntry::separator());
        items.push(
            PopupMenuItem::new(IDM_VIEW_CONFIRM_RECYCLE, "Confirm Recycle Bin delete")
                .checked(self.settings.confirm_recycle_delete)
                .into(),
        );
        items.push(
            PopupMenuItem::new(IDM_VIEW_REOPEN_TABS, "Reopen previous tabs on startup")
                .checked(self.settings.reopen_previous_tabs)
                .into(),
        );
        let is_default_explorer = std::env::current_exe()
            .ok()
            .is_some_and(|exe| inspect_default_explorer_status(&exe).is_fully_registered());
        items.push(
            PopupMenuItem::new(IDM_CMD_DEFAULT_EXPLORER, "Default File Explorer…")
                .glyph(0xE8F4)
                .checked(is_default_explorer)
                .into(),
        );
        items.push(PopupMenuEntry::separator());
        if let Some(ref info) = self.available_update {
            items.push(
                PopupMenuItem::new(
                    IDM_CMD_UPDATE_INSTALL,
                    format!("Install update v{}…", info.version),
                )
                .glyph(0xE896)
                .tone(MenuTone::Accent)
                .default_action(true)
                .enabled(!self.installing_update)
                .into(),
            );
        }
        items.push(
            PopupMenuItem::new(IDM_CMD_UPDATE_CHECK, "Check for updates…")
                .glyph(0xE895)
                .enabled(!self.checking_update && !self.installing_update)
                .into(),
        );
        items.push(
            PopupMenuItem::new(IDM_CMD_CHANNEL_STABLE, "Update channel: Stable")
                .checked(self.settings.update_channel == UpdateChannel::Stable)
                .into(),
        );
        items.push(
            PopupMenuItem::new(IDM_CMD_CHANNEL_PREVIEW, "Update channel: Preview")
                .checked(self.settings.update_channel == UpdateChannel::Preview)
                .into(),
        );
        items.push(PopupMenuEntry::separator());
        {
            let mut recent_items: Vec<PopupMenuEntry> = Vec::new();
            if self.recent_ops.entries().is_empty() {
                recent_items.push(
                    PopupMenuItem::new(0, "No recent operations this session")
                        .enabled(false)
                        .into(),
                );
            } else {
                for (idx, rec) in self.recent_ops.entries().iter().take(10).enumerate() {
                    let glyph = if rec.has_issues { 0xE7BA } else { 0xE73E };
                    recent_items.push(
                        PopupMenuItem::new(IDM_RECENT_OP_BASE + idx as u32, rec.summary.clone())
                            .glyph(glyph)
                            .into(),
                    );
                }
                recent_items.push(PopupMenuEntry::separator());
                recent_items.push(
                    PopupMenuItem::new(IDM_RECENT_OP_CLEAR, "Clear session history")
                        .glyph(0xE74D)
                        .into(),
                );
            }
            items.push(
                PopupSubmenu::new("Recent operations", recent_items)
                    .glyph(0xE81C)
                    .into(),
            );
        }
        items.push(PopupMenuEntry::separator());
        items.push(
            PopupMenuItem::new(
                IDM_CMD_COMMAND_PALETTE,
                "Commands & shortcuts…\tCtrl+Shift+P",
            )
            .glyph(0xE756)
            .into(),
        );
        items.push(
            PopupMenuItem::new(IDM_CMD_ABOUT, "About LightCommander")
                .glyph(0xE946)
                .into(),
        );

        let pt = button_menu_pt(self.hwnd, &self.chrome, ChromeTarget::CmdMore);
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt,
            kind: PopupKind::MoreOrList,
            pin_path: None,
        });
    }

    fn prepare_list_context_menu(&mut self, screen_pt: POINT) {
        let in_flight = self.in_flight_ops();
        let elig = CommandEligibility::compute_with_in_flight(
            self.active_tab(),
            has_clipboard_files(),
            &in_flight,
        );
        let sel_count = self
            .active_tab()
            .committed
            .as_ref()
            .map_or(0, |c| c.selected_keys.len());
        let has_sel = sel_count > 0;
        let focused_target = self.focused_row_target();
        let focused_is_dir = focused_target.as_ref().is_some_and(|(d, _)| *d);
        let focused_is_image = focused_target
            .as_ref()
            .is_some_and(|(d, p)| !d && is_lightframe_image_ext(&file_ext_lower(p)));
        let has_fs = self.active_tab().visible_location().as_fs_path().is_some();
        let lp_avail = self.is_companion_available(CompanionApp::LightPad);
        let lf_avail = self.is_companion_available(CompanionApp::LightFrame);
        let lp_icon = if lp_avail {
            self.companion_icon(CompanionApp::LightPad)
        } else {
            None
        };
        let lf_icon = if lf_avail {
            self.companion_icon(CompanionApp::LightFrame)
        } else {
            None
        };

        // Shift+Right-Click opens native Windows shell context menu directly on FS / Drive items.
        if is_key_down(VK_SHIFT.0 as i32) {
            let shell_paths = self.current_shell_menu_paths();
            if !shell_paths.is_empty() {
                self.deferred_ui = Some(DeferredUiAction::OpenShellMoreOptions {
                    paths: shell_paths,
                    pt: screen_pt,
                });
                return;
            }
        }

        let mut items = Vec::new();

        // Dedicated This PC branch (drives & This PC background — zero inapplicable FS actions).
        if matches!(self.active_tab().visible_location(), Location::ThisPc) {
            if has_sel
                && sel_count == 1
                && let Some((_, ref drive_path)) = focused_target
            {
                let drive_info = self
                    .drives
                    .iter()
                    .find(|d| same_drive_letter(drive_path, &d.root));
                let is_ejectable = drive_info.is_some_and(eject_allowed);
                let is_remote = drive_info.is_some_and(|d| d.drive_type == DRIVE_REMOTE);
                let is_pinned = self.is_path_pinned(drive_path);

                items.push(
                    PopupMenuItem::new(IDM_CMD_OPEN, "Open\tEnter")
                        .glyph(0xEDA2)
                        .tone(MenuTone::Accent)
                        .default_action(true)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_OPEN_TAB, "Open in new tab")
                        .glyph(0xE710)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_OPEN_WIN, "Open in new window")
                        .glyph(0xE8A7)
                        .into(),
                );
                items.push(PopupMenuEntry::separator());
                items.push(
                    if is_pinned {
                        PopupMenuItem::new(IDM_CMD_PIN_FOCUSED, "Remove from Pinned").glyph(0xE77A)
                    } else {
                        PopupMenuItem::new(IDM_CMD_PIN_FOCUSED, "Pin to sidebar")
                            .glyph(0xE718)
                            .tone(MenuTone::Warm)
                    }
                    .into(),
                );
                if is_ejectable {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_EJECT, "Eject")
                            .glyph(0xE8FB)
                            .into(),
                    );
                }
                if is_remote {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_DISCONNECT_DRIVE, "Disconnect network drive")
                            .glyph(0xE8CD)
                            .tone(MenuTone::Danger)
                            .into(),
                    );
                }
                items.push(PopupMenuEntry::separator());
                items.push(
                    PopupMenuItem::new(IDM_CMD_OPEN_TERMINAL, "Open terminal here")
                        .glyph(0xE756)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_COPYPATH, "Copy path\tCtrl+Shift+C")
                        .glyph(0xE71B)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_SHOW_EXPLORER, "Show in File Explorer")
                        .glyph(0xEC50)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_SHELL_MORE, "More options…")
                        .glyph(0xE712)
                        .into(),
                );
                items.push(PopupMenuEntry::separator());
                items.push(
                    PopupMenuItem::new(IDM_CMD_PROPS, "Properties\tAlt+Enter")
                        .glyph(0xE946)
                        .into(),
                );
            } else if has_sel {
                items.push(
                    PopupMenuItem::new(IDM_CMD_COPYPATH, "Copy paths\tCtrl+Shift+C")
                        .glyph(0xE71B)
                        .into(),
                );
            } else {
                items.push(
                    PopupMenuItem::new(IDM_CMD_REFRESH, "Refresh\tF5")
                        .glyph(0xE72C)
                        .enabled(elig.can_refresh)
                        .into(),
                );
            }
            self.deferred_ui = Some(DeferredUiAction::PopupMenu {
                items,
                pt: screen_pt,
                kind: PopupKind::MoreOrList,
                pin_path: None,
            });
            return;
        }

        if let Location::Archive { ref archive, .. } = *self.active_tab().visible_location() {
            let stem = archive_stem(archive);
            let archive_entry = self.focused_archive_entry();
            let entry_is_dir = archive_entry.as_ref().is_some_and(|(d, _, _)| *d);
            if has_sel {
                if sel_count == 1 {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_OPEN, "Open\tEnter")
                            .glyph(if entry_is_dir { 0xED25 } else { 0xE8E5 })
                            .tone(MenuTone::Accent)
                            .default_action(true)
                            .enabled(elig.can_open)
                            .into(),
                    );
                    if entry_is_dir {
                        items.push(
                            PopupMenuItem::new(IDM_CMD_OPEN_TAB, "Open folder in new tab")
                                .glyph(0xE710)
                                .into(),
                        );
                    } else {
                        items.push(
                            PopupMenuItem::new(IDM_CMD_QUICKLOOK, "Quick Look\tSpace")
                                .glyph(0xE890)
                                .into(),
                        );
                    }
                    items.push(PopupMenuEntry::separator());
                }
                items.push(
                    PopupMenuItem::new(IDM_CMD_COPY, "Copy\tCtrl+C")
                        .glyph(0xE8C8)
                        .into(),
                );
                let can_extract_arc =
                    !in_flight.blocks_selection(std::slice::from_ref(archive), false);
                let extract_children = vec![
                    PopupMenuItem::new(IDM_CMD_EXTRACT_TO, "Extract selected to…")
                        .glyph(0xE8B7)
                        .enabled(can_extract_arc)
                        .into(),
                    PopupMenuItem::new(IDM_CMD_EXTRACT_HERE, "Extract all here")
                        .glyph(0xE896)
                        .enabled(can_extract_arc)
                        .into(),
                    PopupMenuItem::new(
                        IDM_CMD_EXTRACT_SUBFOLDER,
                        format!("Extract all to \"{stem}\\\""),
                    )
                    .glyph(0xE8F4)
                    .enabled(can_extract_arc)
                    .into(),
                ];
                items.push(
                    PopupSubmenu::new("Extract", extract_children)
                        .glyph(0xE896)
                        .into(),
                );
                items.push(PopupMenuEntry::separator());
                items.push(
                    PopupMenuItem::new(IDM_CMD_COPY_NAMES, "Copy name(s)")
                        .glyph(0xE8C8)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_COPYPATH, "Copy as path\tCtrl+Shift+C")
                        .glyph(0xE71B)
                        .into(),
                );
            } else {
                let can_extract_arc =
                    !in_flight.blocks_selection(std::slice::from_ref(archive), false);
                let extract_children = vec![
                    PopupMenuItem::new(IDM_CMD_EXTRACT_HERE, "Extract all here")
                        .glyph(0xE896)
                        .tone(MenuTone::Accent)
                        .enabled(can_extract_arc)
                        .into(),
                    PopupMenuItem::new(
                        IDM_CMD_EXTRACT_SUBFOLDER,
                        format!("Extract all to \"{stem}\\\""),
                    )
                    .glyph(0xE8F4)
                    .enabled(can_extract_arc)
                    .into(),
                    PopupMenuItem::new(IDM_CMD_EXTRACT_TO, "Extract all to…")
                        .glyph(0xE8B7)
                        .enabled(can_extract_arc)
                        .into(),
                ];
                items.push(
                    PopupSubmenu::new("Extract", extract_children)
                        .glyph(0xE896)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_REFRESH, "Refresh\tF5")
                        .glyph(0xE72C)
                        .enabled(elig.can_refresh)
                        .into(),
                );
                items.push(PopupMenuEntry::separator());
                items.push(self.build_sort_submenu(false));
                items.push(self.build_view_submenu(false));
            }
            self.deferred_ui = Some(DeferredUiAction::PopupMenu {
                items,
                pt: screen_pt,
                kind: PopupKind::MoreOrList,
                pin_path: None,
            });
            return;
        }

        if matches!(self.active_tab().visible_location(), Location::RecycleBin) {
            if has_sel {
                let rb_sel = capture_recycle_selection(self.active_tab());
                let can_restore_sel =
                    !rb_sel.is_empty() && !in_flight.blocks_recycle_items(&rb_sel);
                items.push(
                    PopupMenuItem::new(IDM_CMD_RECYCLE_RESTORE, "Restore")
                        .glyph(0xE777)
                        .tone(MenuTone::Accent)
                        .default_action(true)
                        .enabled(can_restore_sel)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_RECYCLE_DELETE, "Delete permanently\tDel")
                        .glyph(0xE74D)
                        .tone(MenuTone::Danger)
                        .enabled(elig.can_delete)
                        .into(),
                );
                if elig.can_properties {
                    items.push(PopupMenuEntry::separator());
                    items.push(
                        PopupMenuItem::new(IDM_CMD_PROPS, "Properties\tAlt+Enter")
                            .glyph(0xE946)
                            .into(),
                    );
                }
            } else {
                let total_items = self
                    .active_tab()
                    .committed
                    .as_ref()
                    .map_or(0, |c| c.ordered_indices.len());
                let rb_all = capture_all_recycle_items(self.active_tab());
                items.push(
                    PopupMenuItem::new(IDM_CMD_RECYCLE_RESTORE_ALL, "Restore all items")
                        .glyph(0xE777)
                        .tone(MenuTone::Accent)
                        .enabled(total_items > 0 && !in_flight.blocks_recycle_items(&rb_all))
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_RECYCLE_EMPTY, "Empty Recycle Bin")
                        .glyph(0xE74D)
                        .tone(MenuTone::Danger)
                        .enabled(total_items > 0 && !in_flight.blocks_recycle_bin_empty())
                        .into(),
                );
                items.push(PopupMenuEntry::separator());
                items.push(
                    PopupMenuItem::new(IDM_CMD_REFRESH, "Refresh\tF5")
                        .glyph(0xE72C)
                        .enabled(elig.can_refresh)
                        .into(),
                );
                items.push(PopupMenuEntry::separator());
                items.push(self.build_sort_submenu(true));
                items.push(self.build_view_submenu(false));
                items.push(PopupMenuEntry::separator());
                items.push(
                    PopupMenuItem::new(IDM_CMD_SHOW_EXPLORER, "Open in File Explorer")
                        .glyph(0xEC50)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_RECYCLE_BIN_PROPS, "Properties")
                        .glyph(0xE946)
                        .into(),
                );
            }
            self.deferred_ui = Some(DeferredUiAction::PopupMenu {
                items,
                pt: screen_pt,
                kind: PopupKind::MoreOrList,
                pin_path: None,
            });
            return;
        }

        // Standard filesystem directory (`Location::FsPath`)
        if has_sel {
            let single_dir = sel_count == 1 && focused_is_dir;
            let single_file = sel_count == 1 && !focused_is_dir;
            if sel_count == 1 && elig.can_open {
                items.push(
                    PopupMenuItem::new(IDM_CMD_OPEN, "Open\tEnter")
                        .glyph(if focused_is_dir { 0xED25 } else { 0xE8E5 })
                        .tone(MenuTone::Accent)
                        .default_action(true)
                        .into(),
                );
            }
            if single_dir {
                items.push(
                    PopupMenuItem::new(IDM_CMD_OPEN_TAB, "Open folder in new tab")
                        .glyph(0xE710)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_OPEN_WIN, "Open folder in new window")
                        .glyph(0xE8A7)
                        .into(),
                );
                if let Some((true, ref fp)) = focused_target {
                    let focused_pinned = self.is_path_pinned(fp);
                    items.push(
                        if focused_pinned {
                            PopupMenuItem::new(IDM_CMD_PIN_FOCUSED, "Remove from Pinned")
                                .glyph(0xE77A)
                        } else {
                            PopupMenuItem::new(IDM_CMD_PIN_FOCUSED, "Pin to sidebar")
                                .glyph(0xE718)
                                .tone(MenuTone::Warm)
                        }
                        .into(),
                    );
                    if lf_avail && is_lightframe_folder_allowed(fp) {
                        items.push(
                            PopupMenuItem::new(IDM_CMD_LIGHTFRAME, "Open folder in LightFrame")
                                .app_icon(lf_icon, 0xEB9F)
                                .into(),
                        );
                    }
                    if has_clipboard_files() {
                        items.push(
                            PopupMenuItem::new(IDM_CMD_PASTE_INTO, "Paste into folder")
                                .glyph(0xE77F)
                                .enabled(!in_flight.blocks_new_item_in_dir(fp))
                                .into(),
                        );
                    }
                }
            } else if single_file {
                if let Some((false, ref fp)) = focused_target {
                    append_run_actions(&mut items, fp);
                    if is_archive_path(fp).is_some() {
                        items.push(
                            PopupMenuItem::new(IDM_CMD_OPEN_TAB, "Open archive in new tab")
                                .glyph(0xE710)
                                .into(),
                        );
                    }
                    // Whether it leads to a folder is only looked up when one of these is chosen:
                    // the menu must not wait for a target that may be offline.
                    if is_shortcut_file(fp) {
                        items.push(
                            PopupMenuItem::new(IDM_CMD_OPEN_TAB, "Open folder in new tab")
                                .glyph(0xE710)
                                .into(),
                        );
                        items.push(
                            PopupMenuItem::new(IDM_CMD_OPEN_WIN, "Open folder in new window")
                                .glyph(0xE8A7)
                                .into(),
                        );
                    }
                    if focused_is_image && lf_avail {
                        items.push(
                            PopupMenuItem::new(IDM_CMD_LIGHTFRAME, "Open in LightFrame")
                                .app_icon(lf_icon, 0xEB9F)
                                .into(),
                        );
                    }
                    if lp_avail && is_lightpad_candidate_path(fp) {
                        items.push(
                            PopupMenuItem::new(IDM_CMD_LIGHTPAD, "Open in LightPad")
                                .app_icon(lp_icon, 0xE70F)
                                .into(),
                        );
                    }
                }
                if has_fs {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_OPEN_WITH, "Open with…")
                            .glyph(0xE7AC)
                            .into(),
                    );
                }
            }
            if has_fs && sel_count == 1 {
                items.push(
                    PopupMenuItem::new(IDM_CMD_QUICKLOOK, "Quick Look\tSpace")
                        .glyph(0xE890)
                        .into(),
                );
            }
            if has_fs
                && single_file
                && let Some((false, ref fp)) = focused_target
                && is_archive_path(fp).is_some()
            {
                let stem = archive_stem(fp);
                let can_extract_fp = !in_flight.blocks_selection(std::slice::from_ref(fp), false);
                let extract_children = vec![
                    PopupMenuItem::new(IDM_CMD_EXTRACT_HERE, "Extract here")
                        .glyph(0xE896)
                        .enabled(can_extract_fp)
                        .into(),
                    PopupMenuItem::new(
                        IDM_CMD_EXTRACT_SUBFOLDER,
                        format!("Extract to \"{stem}\\\""),
                    )
                    .glyph(0xE8F4)
                    .enabled(can_extract_fp)
                    .into(),
                    PopupMenuItem::new(IDM_CMD_EXTRACT_TO, "Extract to…")
                        .glyph(0xE8B7)
                        .enabled(can_extract_fp)
                        .into(),
                ];
                items.push(PopupMenuEntry::separator());
                items.push(
                    PopupSubmenu::new("Extract", extract_children)
                        .glyph(0xE896)
                        .into(),
                );
            }
            if has_fs && sel_count > 0 {
                let can_compress =
                    capture_conflict_free_selection(self.active_tab(), &in_flight, false)
                        .is_some_and(|cap| !in_flight.blocks_new_item_in_dir(&cap.committed_dir));
                let compress_children = vec![
                    PopupMenuItem::new(IDM_CMD_COMPRESS_ZIP, "Compress to ZIP")
                        .glyph(0xE7B8)
                        .enabled(can_compress)
                        .into(),
                    PopupMenuItem::new(IDM_CMD_COMPRESS_7Z, "Compress to 7z")
                        .glyph(0xE7B8)
                        .enabled(can_compress)
                        .into(),
                ];
                items.push(
                    PopupSubmenu::new("Compress", compress_children)
                        .glyph(0xE7B8)
                        .into(),
                );
            }
            if has_fs {
                let can_duplicate =
                    capture_conflict_free_selection(self.active_tab(), &in_flight, false)
                        .is_some_and(|cap| !in_flight.blocks_new_item_in_dir(&cap.committed_dir));
                let can_multi_rename =
                    capture_conflict_free_selection(self.active_tab(), &in_flight, true)
                        .is_some_and(|cap| cap.sources.len() > 1);
                items.push(PopupMenuEntry::separator());
                items.push(
                    PopupMenuItem::new(IDM_CMD_CUT, "Cut\tCtrl+X")
                        .glyph(0xE8C6)
                        .enabled(elig.can_cut)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_COPY, "Copy\tCtrl+C")
                        .glyph(0xE8C8)
                        .enabled(elig.can_copy)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_QUICK_DUPLICATE, "Duplicate\tCtrl+D")
                        .glyph(0xE8C8)
                        .enabled(can_duplicate)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_MOVE_TO, "Move to…\tCtrl+Shift+M")
                        .glyph(0xE8DE)
                        .enabled(elig.can_move_to)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_COPY_TO, "Copy to…")
                        .glyph(0xE8C8)
                        .enabled(elig.can_copy_to)
                        .into(),
                );
                if sel_count == 1 {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_CREATE_SHORTCUT, "Create shortcut")
                            .glyph(0xE71B)
                            .into(),
                    );
                }
                if sel_count > 1 {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_MULTI_RENAME, "Multi-Rename…\tF2")
                            .glyph(0xE8AC)
                            .enabled(can_multi_rename)
                            .into(),
                    );
                } else {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_RENAME, "Rename\tF2")
                            .glyph(0xE8AC)
                            .enabled(elig.can_rename)
                            .into(),
                    );
                }
                items.push(
                    PopupMenuItem::new(IDM_CMD_DELETE, "Delete\tDel")
                        .glyph(0xE74D)
                        .tone(MenuTone::Danger)
                        .enabled(elig.can_delete)
                        .into(),
                );
            }
            items.push(PopupMenuEntry::separator());
            if elig.can_copy_as_path {
                items.push(
                    PopupMenuItem::new(IDM_CMD_COPYPATH, "Copy as path\tCtrl+Shift+C")
                        .glyph(0xE71B)
                        .into(),
                );
            }
            items.push(
                PopupMenuItem::new(IDM_CMD_COPY_NAMES, "Copy name(s)")
                    .glyph(0xE8C8)
                    .into(),
            );
            if has_fs {
                items.push(
                    PopupMenuItem::new(IDM_CMD_COPY_REL_PATH, "Copy relative path")
                        .glyph(0xE8C8)
                        .into(),
                );
                if sel_count == 1 {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_OPEN_TERMINAL, "Open terminal here")
                            .glyph(0xE756)
                            .into(),
                    );
                }
                if sel_count == 1 && self.active_tab().is_showing_search_results() {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_OPEN_FILE_LOCATION, "Open file location")
                            .glyph(0xED25)
                            .into(),
                    );
                }
                if sel_count == 1 {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_SHOW_EXPLORER, "Show in File Explorer")
                            .glyph(0xEC50)
                            .into(),
                    );
                }
                items.push(
                    PopupMenuItem::new(IDM_CMD_SHELL_MORE, "More options…")
                        .glyph(0xE712)
                        .into(),
                );
            }
            if elig.can_properties {
                items.push(PopupMenuEntry::separator());
                items.push(
                    PopupMenuItem::new(IDM_CMD_PROPS, "Properties\tAlt+Enter")
                        .glyph(0xE946)
                        .into(),
                );
            }
        } else {
            // Background context menu in `Location::FsPath`
            if has_fs {
                items.push(
                    PopupMenuItem::new(IDM_CMD_PASTE, "Paste\tCtrl+V")
                        .glyph(0xE77F)
                        .enabled(elig.can_paste)
                        .into(),
                );
                if has_clipboard_files() {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_PASTE_SHORTCUT, "Paste shortcut")
                            .glyph(0xE71B)
                            .into(),
                    );
                }
                if let Some(undo_lbl) = self.undo_stack.peek_undo_label() {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_UNDO, format!("Undo {undo_lbl}\tCtrl+Z"))
                            .glyph(0xE7A7)
                            .into(),
                    );
                }
                if let Some(redo_lbl) = self.undo_stack.peek_redo_label() {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_REDO, format!("Redo {redo_lbl}\tCtrl+Y"))
                            .glyph(0xE7A6)
                            .into(),
                    );
                }
                let new_children = vec![
                    PopupMenuItem::new(IDM_CMD_NEWFOLDER, "Folder\tCtrl+Shift+N")
                        .glyph(0xE8F4)
                        .tone(MenuTone::Accent)
                        .enabled(elig.can_new_folder)
                        .into(),
                    PopupMenuItem::new(IDM_CMD_NEW_TEXT_FILE, "Text file (.txt)")
                        .glyph(0xE8A5)
                        .enabled(elig.can_new_folder)
                        .into(),
                ];
                items.push(PopupSubmenu::new("New", new_children).glyph(0xE710).into());
            }
            items.push(
                PopupMenuItem::new(IDM_CMD_REFRESH, "Refresh\tF5")
                    .glyph(0xE72C)
                    .enabled(elig.can_refresh)
                    .into(),
            );
            items.push(PopupMenuEntry::separator());
            items.push(self.build_sort_submenu(false));
            items.push(self.build_view_submenu(true));
            if has_fs {
                let ev_avail = self.is_everything_available();
                let ev_icon = if ev_avail {
                    self.everything_icon()
                } else {
                    None
                };
                let cur_dir = self.active_tab().visible_location().as_fs_path().cloned();
                items.push(PopupMenuEntry::separator());
                let cur_pinned = cur_dir.as_ref().is_some_and(|p| self.is_path_pinned(p));
                items.push(
                    if cur_pinned {
                        PopupMenuItem::new(IDM_CMD_PIN, "Unpin current folder").glyph(0xE77A)
                    } else {
                        PopupMenuItem::new(IDM_CMD_PIN, "Pin current folder")
                            .glyph(0xE718)
                            .tone(MenuTone::Warm)
                    }
                    .into(),
                );
                if lf_avail && cur_dir.as_ref().is_some_and(is_lightframe_folder_allowed) {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_LIGHTFRAME, "Open folder in LightFrame")
                            .app_icon(lf_icon, 0xEB9F)
                            .into(),
                    );
                }
                if ev_avail {
                    items.push(
                        PopupMenuItem::new(
                            IDM_CMD_EVERYTHING,
                            "Open folder in Everything\tCtrl+Shift+F",
                        )
                        .app_icon(ev_icon, 0xE721)
                        .into(),
                    );
                }
                items.push(
                    PopupMenuItem::new(IDM_CMD_COPYPATH, "Copy folder path")
                        .glyph(0xE71B)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_OPEN_TERMINAL, "Open terminal here")
                        .glyph(0xE756)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_SHOW_EXPLORER, "Show in File Explorer")
                        .glyph(0xEC50)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_SHELL_MORE, "More options…")
                        .glyph(0xE712)
                        .into(),
                );
                items.push(PopupMenuEntry::separator());
                items.push(
                    PopupMenuItem::new(IDM_CMD_PROPS, "Properties\tAlt+Enter")
                        .glyph(0xE946)
                        .into(),
                );
            }
        }
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt: screen_pt,
            kind: PopupKind::MoreOrList,
            pin_path: None,
        });
    }

    fn prepare_tree_context_menu(&mut self, screen_pt: POINT) {
        let mut client_pt = screen_pt;
        unsafe {
            let _ = ScreenToClient(self.treeview.hwnd, &mut client_pt);
        }
        let mut ht = TVHITTESTINFO {
            pt: client_pt,
            ..Default::default()
        };
        let hitem = unsafe {
            SendMessageW(
                self.treeview.hwnd,
                TVM_HITTEST,
                None,
                Some(LPARAM(&mut ht as *mut _ as isize)),
            )
            .0
        };
        self.prepare_tree_context_menu_for_hitem(hitem, screen_pt);
    }

    fn prepare_tree_context_menu_for_hitem(&mut self, hitem: isize, screen_pt: POINT) {
        let Some(meta) = self.treeview.node_by_hitem(hitem).cloned() else {
            return;
        };
        let lf_avail = self.is_companion_available(CompanionApp::LightFrame);
        let lf_icon = if lf_avail {
            self.companion_icon(CompanionApp::LightFrame)
        } else {
            None
        };
        let ev_avail = self.is_everything_available();
        let ev_icon = if ev_avail {
            self.everything_icon()
        } else {
            None
        };
        match meta.kind {
            TreeNodeKind::Pin { index, path } => {
                let mut items = vec![
                    PopupMenuItem::new(IDM_PIN_OPEN, "Open")
                        .glyph(0xED25)
                        .tone(MenuTone::Accent)
                        .default_action(true)
                        .into(),
                    PopupMenuItem::new(IDM_PIN_OPEN_TAB, "Open in new tab")
                        .glyph(0xE710)
                        .into(),
                    PopupMenuItem::new(IDM_TREE_OPEN_WIN, "Open in new window")
                        .glyph(0xE8A7)
                        .into(),
                    PopupMenuEntry::separator(),
                ];
                append_tree_folder_actions(
                    &mut items,
                    lf_avail && is_lightframe_folder_allowed(&path),
                    lf_icon,
                    ev_avail,
                    ev_icon,
                );
                let pin_count = self.settings.pins.len();
                items.extend([
                    PopupMenuEntry::separator(),
                    PopupMenuItem::new(IDM_PIN_MOVE_UP, "Move up")
                        .glyph(0xE74A)
                        .enabled(index > 0)
                        .into(),
                    PopupMenuItem::new(IDM_PIN_MOVE_DOWN, "Move down")
                        .glyph(0xE74B)
                        .enabled(index + 1 < pin_count)
                        .into(),
                    PopupMenuItem::new(IDM_PIN_REMOVE, "Remove from Pinned")
                        .glyph(0xE77A)
                        .tone(MenuTone::Danger)
                        .into(),
                ]);
                self.deferred_ui = Some(DeferredUiAction::PopupMenu {
                    items,
                    pt: screen_pt,
                    kind: PopupKind::TreePin(index),
                    pin_path: Some(path),
                });
            }
            TreeNodeKind::Drive { path } | TreeNodeKind::Folder { path } => {
                let s = path.to_string_lossy();
                let is_pinned = self
                    .settings
                    .pins
                    .iter()
                    .any(|p| p.path.eq_ignore_ascii_case(&s));
                let is_drive = is_drive_root(&path);
                let drive_info = if is_drive {
                    self.drives
                        .iter()
                        .find(|drive| same_drive_letter(&path, &drive.root))
                } else {
                    None
                };
                let mut items = vec![
                    PopupMenuItem::new(IDM_TREE_OPEN, "Open")
                        .glyph(if is_drive { 0xEDA2 } else { 0xED25 })
                        .tone(MenuTone::Accent)
                        .default_action(true)
                        .into(),
                    PopupMenuItem::new(IDM_TREE_OPEN_TAB, "Open in new tab")
                        .glyph(0xE710)
                        .into(),
                    PopupMenuItem::new(IDM_TREE_OPEN_WIN, "Open in new window")
                        .glyph(0xE8A7)
                        .into(),
                    PopupMenuEntry::separator(),
                    if is_pinned {
                        PopupMenuItem::new(IDM_TREE_PIN_TOGGLE, "Remove from Pinned").glyph(0xE77A)
                    } else {
                        PopupMenuItem::new(IDM_TREE_PIN_TOGGLE, "Pin to sidebar")
                            .glyph(0xE718)
                            .tone(MenuTone::Warm)
                    }
                    .into(),
                ];
                if drive_info.is_some_and(eject_allowed) {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_EJECT, "Eject")
                            .glyph(0xE8FB)
                            .into(),
                    );
                }
                if drive_info.is_some_and(|d| d.drive_type == DRIVE_REMOTE) {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_DISCONNECT_DRIVE, "Disconnect network drive")
                            .glyph(0xE8CD)
                            .tone(MenuTone::Danger)
                            .into(),
                    );
                }
                items.push(PopupMenuEntry::separator());
                append_tree_folder_actions(
                    &mut items,
                    lf_avail && is_lightframe_folder_allowed(&path),
                    lf_icon,
                    ev_avail,
                    ev_icon,
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_SHELL_MORE, "More options…")
                        .glyph(0xE712)
                        .into(),
                );
                self.deferred_ui = Some(DeferredUiAction::PopupMenu {
                    items,
                    pt: screen_pt,
                    kind: PopupKind::TreeNode(Location::FsPath(path.clone())),
                    pin_path: Some(path),
                });
            }
            TreeNodeKind::ThisPc => {
                let items = vec![
                    PopupMenuItem::new(IDM_TREE_OPEN, "Open")
                        .glyph(0xE7F8)
                        .tone(MenuTone::Accent)
                        .default_action(true)
                        .into(),
                    PopupMenuItem::new(IDM_TREE_OPEN_TAB, "Open in new tab")
                        .glyph(0xE710)
                        .into(),
                ];
                self.deferred_ui = Some(DeferredUiAction::PopupMenu {
                    items,
                    pt: screen_pt,
                    kind: PopupKind::TreeNode(Location::ThisPc),
                    pin_path: None,
                });
            }
            TreeNodeKind::RecycleBin => {
                let known_empty = self.tabs.iter().any(|t| {
                    t.committed.as_ref().is_some_and(|v| {
                        matches!(v.location, Location::RecycleBin)
                            && !v.is_streaming
                            && v.snapshot.entries.is_empty()
                    })
                });
                let items = vec![
                    PopupMenuItem::new(IDM_TREE_OPEN, "Open")
                        .glyph(0xE74D)
                        .tone(MenuTone::Accent)
                        .default_action(true)
                        .into(),
                    PopupMenuItem::new(IDM_TREE_OPEN_TAB, "Open in new tab")
                        .glyph(0xE710)
                        .into(),
                    PopupMenuItem::new(IDM_TREE_OPEN_WIN, "Open in new window")
                        .glyph(0xE8A7)
                        .into(),
                    PopupMenuEntry::separator(),
                    PopupMenuItem::new(IDM_TREE_EMPTY_RECYCLE, "Empty Recycle Bin")
                        .glyph(0xE74D)
                        .tone(MenuTone::Danger)
                        .enabled(!known_empty && !self.in_flight_ops().blocks_recycle_bin_empty())
                        .into(),
                    PopupMenuItem::new(IDM_TREE_SHOW_EXPLORER, "Open in File Explorer")
                        .glyph(0xEC50)
                        .into(),
                    PopupMenuItem::new(IDM_CMD_RECYCLE_BIN_PROPS, "Properties")
                        .glyph(0xE946)
                        .into(),
                ];
                self.deferred_ui = Some(DeferredUiAction::PopupMenu {
                    items,
                    pt: screen_pt,
                    kind: PopupKind::TreeNode(Location::RecycleBin),
                    pin_path: None,
                });
            }
            TreeNodeKind::PinnedHeader | TreeNodeKind::More { .. } => {}
        }
    }

    fn prepare_header_context_menu(&mut self, screen_pt: POINT) {
        let clicked_col = self.listview.hit_test_header_column(screen_pt);
        let enabled_cols = self.settings.effective_details_columns();
        let mut quick_cols: Vec<String> = Vec::new();
        let mut push_unique = |canon: &str| {
            if !canon.eq_ignore_ascii_case(COL_NAME)
                && !canon.eq_ignore_ascii_case(COL_FOLDER)
                && !quick_cols.iter().any(|c| c.eq_ignore_ascii_case(canon))
                && quick_cols.len() < 32
            {
                quick_cols.push(canon.to_string());
            }
        };
        for base in [COL_DATE_MODIFIED, COL_TYPE, COL_SIZE, COL_DATE_CREATED] {
            push_unique(base);
        }
        for active in &enabled_cols {
            push_unique(active);
        }
        for suggested in [
            "System.Author",
            "System.Keywords",
            "System.Title",
            COL_DATE_ACCESSED,
            COL_ATTRIBUTES,
            COL_EXTENSION,
        ] {
            push_unique(suggested);
        }

        let mut items: Vec<PopupMenuEntry> = vec![
            PopupMenuItem::new(IDM_COL_SIZE_ONE, "Size Column to Fit")
                .enabled(clicked_col.is_some())
                .into(),
            PopupMenuItem::new(IDM_COL_SIZE_ALL, "Size All Columns to Fit").into(),
            PopupMenuEntry::separator(),
            PopupMenuItem::new(0, "Name")
                .checked(true)
                .enabled(false)
                .into(),
        ];
        for (idx, canon) in quick_cols.iter().enumerate() {
            let desc = resolve_descriptor_by_canonical(canon, &self.column_catalog);
            let is_checked = enabled_cols.iter().any(|c| c.eq_ignore_ascii_case(canon));
            items.push(
                PopupMenuItem::new(IDM_COL_TOGGLE_BASE + idx as u32, desc.display_name)
                    .checked(is_checked)
                    .into(),
            );
        }
        items.push(PopupMenuEntry::separator());
        items.push(PopupMenuItem::new(IDM_COL_MORE, "More...").into());
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt: screen_pt,
            kind: PopupKind::ColumnHeader {
                clicked_col,
                quick_cols,
            },
            pin_path: None,
        });
    }

    fn prepare_tab_context_menu(&mut self, tab_idx: usize, screen_pt: POINT) {
        if tab_idx >= self.tabs.len() {
            return;
        }
        let tab_count = self.tabs.len();
        let has_right = tab_idx + 1 < tab_count;
        let has_others = tab_count > 1;
        let has_closed = !self.closed_tabs.is_empty();
        let mut items = vec![
            PopupMenuItem::new(IDM_TAB_DUPLICATE, "Duplicate tab\tCtrl+Shift+D")
                .glyph(0xE8C8)
                .into(),
            PopupMenuItem::new(IDM_TAB_COPY_PATH, "Copy path")
                .glyph(0xE71B)
                .into(),
            PopupMenuEntry::separator(),
            PopupMenuItem::new(IDM_TAB_CLOSE, "Close tab\tCtrl+W")
                .glyph(0xE711)
                .into(),
        ];
        if has_others {
            items.push(PopupMenuItem::new(IDM_TAB_CLOSE_OTHERS, "Close other tabs").into());
        }
        if has_right {
            items.push(PopupMenuItem::new(IDM_TAB_CLOSE_RIGHT, "Close tabs to the right").into());
        }
        if has_closed {
            items.push(PopupMenuEntry::separator());
            items.push(
                PopupMenuItem::new(IDM_TAB_REOPEN, "Reopen closed tab\tCtrl+Shift+T")
                    .glyph(0xE7A7)
                    .into(),
            );
        }
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt: screen_pt,
            kind: PopupKind::TabContext(tab_idx),
            pin_path: None,
        });
    }

    fn prepare_breadcrumb_context_menu(&mut self, loc: Location, screen_pt: POINT) {
        let is_fs = loc.as_fs_path().is_some();
        let mut items = vec![
            PopupMenuItem::new(IDM_BREAD_OPEN_TAB, "Open in new tab")
                .glyph(0xE710)
                .into(),
            PopupMenuItem::new(IDM_BREAD_COPY_PATH, "Copy path")
                .glyph(0xE71B)
                .into(),
        ];
        if is_fs {
            items.push(
                PopupMenuItem::new(IDM_BREAD_OPEN_TERMINAL, "Open terminal here")
                    .glyph(0xE756)
                    .into(),
            );
        }
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt: screen_pt,
            kind: PopupKind::BreadcrumbContext(loc),
            pin_path: None,
        });
    }

    fn prepare_breadcrumb_children_menu(&mut self, loc: Location, sep_rect: RECT) {
        if let Some(prev) = self.breadcrumb_cancel.take() {
            prev.store(true, Ordering::Release);
        }
        self.breadcrumb_req_gen = self.breadcrumb_req_gen.wrapping_add(1);
        match loc {
            Location::ThisPc => {
                let children: Vec<(String, Location)> = self
                    .drives
                    .iter()
                    .map(|dr| (dr.list_name(), Location::FsPath(dr.root.clone())))
                    .collect();
                self.show_breadcrumb_children_popup(children, None, false, sep_rect);
            }
            Location::FsPath(dir) => {
                let cancel = Arc::new(AtomicBool::new(false));
                self.breadcrumb_cancel = Some(Arc::clone(&cancel));
                self.jobs.spawn_breadcrumb_children(
                    self.breadcrumb_req_gen,
                    dir,
                    sep_rect,
                    self.settings.show_hidden,
                    self.settings.show_protected_system,
                    cancel,
                );
            }
            _ => {}
        }
    }

    fn show_breadcrumb_children_popup(
        &mut self,
        children_locs: Vec<(String, Location)>,
        parent_dir: Option<WidePath>,
        has_more: bool,
        sep_rect: RECT,
    ) {
        if children_locs.is_empty() {
            return;
        }
        let mut items = Vec::with_capacity(children_locs.len() + usize::from(has_more) * 2);
        let mut locs = Vec::with_capacity(children_locs.len() + usize::from(has_more));
        for (idx, (label, child_loc)) in children_locs.into_iter().enumerate() {
            items.push(
                PopupMenuItem::new(IDM_BASE_BREAD_CHILD + idx as u32, label)
                    .glyph(0xED25)
                    .into(),
            );
            locs.push(child_loc);
        }
        if has_more && let Some(dir) = parent_dir {
            let idx = locs.len();
            items.push(PopupMenuEntry::separator());
            items.push(
                PopupMenuItem::new(
                    IDM_BASE_BREAD_CHILD + idx as u32,
                    format!("Open \"{}\" to view all…", dir.display_name()),
                )
                .glyph(0xE8B7)
                .into(),
            );
            locs.push(Location::FsPath(dir));
        }
        let pt = client_pt_to_screen(self.hwnd, sep_rect.left, sep_rect.bottom);
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt,
            kind: PopupKind::BreadcrumbChildren(locs),
            pin_path: None,
        });
    }

    fn dispatch_popup_command(&mut self, kind: PopupKind, cmd: u32, pin_path: Option<WidePath>) {
        if cmd == 0 {
            return;
        }
        match kind {
            PopupKind::Elided => {
                if cmd >= IDM_BASE_ELIDED {
                    let idx = (cmd - IDM_BASE_ELIDED) as usize;
                    if let Some((_, loc)) = self.chrome.elided_locations.get(idx).cloned() {
                        self.start_navigation(self.active_tab, loc, None, None);
                    }
                }
            }
            PopupKind::TabOverflow => {
                if cmd >= IDM_BASE_TAB {
                    let idx = (cmd - IDM_BASE_TAB) as usize;
                    self.switch_to_tab(idx);
                }
            }
            PopupKind::Sort => match cmd {
                IDM_SORT_NAME => self.execute_command(Command::SortBy(SortColumn::Name)),
                IDM_SORT_DATE => self.execute_command(Command::SortBy(SortColumn::DateModified)),
                IDM_SORT_TYPE => self.execute_command(Command::SortBy(SortColumn::Type)),
                IDM_SORT_SIZE => self.execute_command(Command::SortBy(SortColumn::Size)),
                IDM_SORT_CREATED => self.execute_command(Command::SortBy(SortColumn::DateCreated)),
                IDM_SORT_ACCESSED => {
                    self.execute_command(Command::SortBy(SortColumn::DateAccessed))
                }
                IDM_SORT_ATTRS => self.execute_command(Command::SortBy(SortColumn::Attributes)),
                IDM_SORT_EXT => self.execute_command(Command::SortBy(SortColumn::Extension)),
                IDM_SORT_FOLDER => self.execute_command(Command::SortBy(SortColumn::Folder)),
                IDM_SORT_ASC => self.set_sort_direction(SortDirection::Ascending),
                IDM_SORT_DESC => self.set_sort_direction(SortDirection::Descending),
                IDM_SORT_REMEMBER => self.execute_command(Command::RememberFolderSort),
                IDM_SORT_RESET => self.execute_command(Command::ResetFolderSort),
                _ => {}
            },
            PopupKind::View => match cmd {
                IDM_VIEW_NAVPANE => self.execute_command(Command::ToggleNavPane),
                IDM_VIEW_SYNC_TREE => self.execute_command(Command::SyncTreeToFolder),
                IDM_VIEW_HIDDEN => self.execute_command(Command::ToggleHidden),
                IDM_VIEW_PROTECTED_OS => self.execute_command(Command::ToggleProtectedSystem),
                IDM_VIEW_COMPACT => self.execute_command(Command::ToggleCompactRows),
                IDM_VIEW_DETAILS => {
                    self.execute_command(Command::SetFolderView(FolderViewMode::Detailed))
                }
                IDM_VIEW_LIST => self.execute_command(Command::SetFolderView(FolderViewMode::List)),
                IDM_VIEW_SMALL => {
                    self.execute_command(Command::SetFolderView(FolderViewMode::SmallIcons))
                }
                IDM_VIEW_THUMBS => {
                    self.execute_command(Command::SetFolderView(FolderViewMode::Thumbnails))
                }
                IDM_SORT_REMEMBER => self.execute_command(Command::RememberFolderSort),
                IDM_SORT_RESET => self.execute_command(Command::ResetFolderSort),
                _ => {}
            },
            PopupKind::Filter => match cmd {
                IDM_FILTER_SUBFOLDERS => self.execute_command(Command::ToggleSearchSubfolders),
                IDM_FILTER_REGEX => self.execute_command(Command::ToggleSearchRegex),
                IDM_FILTER_EVERYTHING_IDX => self.execute_command(Command::ToggleSearchEverything),
                IDM_CMD_EVERYTHING => self.execute_command(Command::OpenInEverything),
                IDM_CMD_CLEAR_FILTER => self.execute_command(Command::ClearFilter),
                _ => {}
            },
            PopupKind::MoreOrList => {
                self.dispatch_menu_id(cmd);
            }
            PopupKind::EverythingConfig => match cmd {
                IDM_CMD_EV_AUTO => {
                    self.settings.everything_mode = EverythingMode::Auto;
                    self.settings.everything_custom_path.clear();
                    self.dirty_settings.everything = true;
                    self.everything_available = None;
                    self.companion_icons.invalidate(AppIconSlot::Everything);
                }
                IDM_CMD_EV_DISABLE => {
                    self.settings.everything_mode = EverythingMode::Disabled;
                    self.dirty_settings.everything = true;
                    self.everything_available = Some(false);
                    self.companion_icons.invalidate(AppIconSlot::Everything);
                }
                IDM_CMD_EV_CHOOSE => {
                    self.deferred_ui = Some(DeferredUiAction::PickEverythingExe);
                }
                _ => {}
            },
            PopupKind::LightPadConfig => match cmd {
                IDM_CMD_LP_AUTO => {
                    self.settings.lightpad_mode = EverythingMode::Auto;
                    self.settings.lightpad_custom_path.clear();
                    self.dirty_settings.companions = true;
                    self.lightpad_available = None;
                    self.companion_icons.invalidate(AppIconSlot::LightPad);
                }
                IDM_CMD_LP_DISABLE => {
                    self.settings.lightpad_mode = EverythingMode::Disabled;
                    self.dirty_settings.companions = true;
                    self.lightpad_available = Some(false);
                    self.companion_icons.invalidate(AppIconSlot::LightPad);
                }
                IDM_CMD_LP_CHOOSE => {
                    self.deferred_ui =
                        Some(DeferredUiAction::PickCompanionExe(CompanionApp::LightPad));
                }
                _ => {}
            },
            PopupKind::LightFrameConfig => match cmd {
                IDM_CMD_LF_AUTO => {
                    self.settings.lightframe_mode = EverythingMode::Auto;
                    self.settings.lightframe_custom_path.clear();
                    self.dirty_settings.companions = true;
                    self.lightframe_available = None;
                    self.companion_icons.invalidate(AppIconSlot::LightFrame);
                }
                IDM_CMD_LF_DISABLE => {
                    self.settings.lightframe_mode = EverythingMode::Disabled;
                    self.dirty_settings.companions = true;
                    self.lightframe_available = Some(false);
                    self.companion_icons.invalidate(AppIconSlot::LightFrame);
                }
                IDM_CMD_LF_CHOOSE => {
                    self.deferred_ui =
                        Some(DeferredUiAction::PickCompanionExe(CompanionApp::LightFrame));
                }
                _ => {}
            },
            PopupKind::TreePin(index) => match cmd {
                IDM_PIN_OPEN => {
                    if let Some(p) = pin_path {
                        self.start_navigation(self.active_tab, Location::FsPath(p), None, None);
                    }
                }
                IDM_PIN_OPEN_TAB => {
                    if let Some(p) = pin_path {
                        self.open_tab(Location::FsPath(p), false);
                    }
                }
                IDM_TREE_OPEN_WIN => {
                    if let Some(p) = pin_path {
                        launch_new_window_at(&Location::FsPath(p));
                    }
                }
                IDM_TREE_LIGHTFRAME => {
                    if let Some(p) = pin_path {
                        let _ = launch_companion(
                            CompanionApp::LightFrame,
                            self.settings.lightframe_mode,
                            &self.settings.lightframe_custom_path,
                            &[p],
                        );
                    }
                }
                IDM_TREE_EVERYTHING => {
                    if let Some(p) = pin_path {
                        self.launch_everything_dir(&p);
                    }
                }
                IDM_TREE_OPEN_TERMINAL => {
                    if let Some(p) = pin_path {
                        self.deferred_ui = Some(DeferredUiAction::OpenTerminalHere(p));
                    }
                }
                IDM_TREE_COPY_PATH => {
                    if let Some(p) = pin_path {
                        let text = format!("\"{}\"", p.to_string_lossy());
                        copy_unicode_text_to_clipboard(self.hwnd, &text);
                    }
                }
                IDM_TREE_SHOW_EXPLORER => {
                    if let Some(p) = pin_path {
                        self.deferred_ui = Some(DeferredUiAction::ShowInExplorer {
                            path: p,
                            select_item: false,
                        });
                    }
                }
                IDM_TREE_PROPS => {
                    if let Some(p) = pin_path {
                        self.deferred_ui = Some(DeferredUiAction::ShowProperties(p));
                    }
                }
                IDM_PIN_MOVE_UP => self.move_pin(index, -1),
                IDM_PIN_MOVE_DOWN => self.move_pin(index, 1),
                IDM_PIN_REMOVE => self.remove_pin_at(index),
                _ => {}
            },
            PopupKind::TreeNode(loc) => match cmd {
                IDM_TREE_OPEN => {
                    self.start_navigation(self.active_tab, loc, None, None);
                }
                IDM_TREE_OPEN_TAB => {
                    self.open_tab(loc, false);
                }
                IDM_TREE_OPEN_WIN => {
                    launch_new_window_at(&loc);
                }
                IDM_TREE_PIN_TOGGLE => {
                    if let Some(p) = pin_path {
                        self.toggle_pin_path(&p);
                    }
                }
                IDM_TREE_LIGHTFRAME => {
                    if let Some(p) = pin_path {
                        let _ = launch_companion(
                            CompanionApp::LightFrame,
                            self.settings.lightframe_mode,
                            &self.settings.lightframe_custom_path,
                            &[p],
                        );
                    }
                }
                IDM_TREE_EVERYTHING => {
                    if let Some(p) = pin_path {
                        self.launch_everything_dir(&p);
                    }
                }
                IDM_TREE_OPEN_TERMINAL => {
                    if let Some(p) = pin_path {
                        self.deferred_ui = Some(DeferredUiAction::OpenTerminalHere(p));
                    }
                }
                IDM_TREE_COPY_PATH => {
                    if let Some(p) = pin_path {
                        let text = format!("\"{}\"", p.to_string_lossy());
                        copy_unicode_text_to_clipboard(self.hwnd, &text);
                    }
                }
                IDM_TREE_SHOW_EXPLORER => {
                    if let Some(p) = pin_path {
                        self.deferred_ui = Some(DeferredUiAction::ShowInExplorer {
                            path: p,
                            select_item: false,
                        });
                    } else if matches!(loc, Location::RecycleBin) {
                        self.deferred_ui = Some(DeferredUiAction::OpenRecycleBinInExplorer);
                    }
                }
                IDM_TREE_EMPTY_RECYCLE => {
                    self.execute_command(Command::EmptyRecycleBin);
                }
                IDM_TREE_PROPS => {
                    if let Some(p) = pin_path {
                        if is_drive_root(&p) {
                            self.deferred_ui = Some(DeferredUiAction::ShowDriveProperties(p));
                        } else {
                            self.deferred_ui = Some(DeferredUiAction::ShowProperties(p));
                        }
                    }
                }
                IDM_CMD_RECYCLE_BIN_PROPS => {
                    self.deferred_ui = Some(DeferredUiAction::ShowRecycleBinProperties);
                }
                IDM_CMD_EJECT => {
                    if let Some(p) = pin_path {
                        self.queue_eject(p);
                    }
                }
                IDM_CMD_DISCONNECT_DRIVE => {
                    if let Some(p) = pin_path {
                        self.deferred_ui = Some(DeferredUiAction::DisconnectDrive(p));
                    }
                }
                IDM_CMD_SHELL_MORE => {
                    if let Some(p) = pin_path {
                        let mut pt = POINT::default();
                        unsafe {
                            let _ = GetCursorPos(&mut pt);
                        }
                        self.deferred_ui =
                            Some(DeferredUiAction::OpenShellMoreOptions { paths: vec![p], pt });
                    }
                }
                _ => {}
            },
            PopupKind::TabContext(tab_idx) => match cmd {
                IDM_TAB_DUPLICATE => {
                    if tab_idx < self.tabs.len() {
                        self.switch_to_tab(tab_idx);
                        self.duplicate_active_tab();
                    }
                }
                IDM_TAB_CLOSE => self.close_tab(tab_idx),
                IDM_TAB_CLOSE_OTHERS => self.close_other_tabs(tab_idx),
                IDM_TAB_CLOSE_RIGHT => self.close_tabs_to_right(tab_idx),
                IDM_TAB_REOPEN => self.reopen_closed_tab(),
                IDM_TAB_COPY_PATH => {
                    if let Some(t) = self.tabs.get(tab_idx) {
                        let text = format!("\"{}\"", t.visible_location().edit_string());
                        copy_unicode_text_to_clipboard(self.hwnd, &text);
                    }
                }
                _ => {}
            },
            PopupKind::BreadcrumbContext(loc) => match cmd {
                IDM_BREAD_OPEN_TAB => self.open_tab(loc, false),
                IDM_BREAD_COPY_PATH => {
                    let text = format!("\"{}\"", loc.edit_string());
                    copy_unicode_text_to_clipboard(self.hwnd, &text);
                }
                IDM_BREAD_OPEN_TERMINAL => {
                    if let Location::FsPath(wp) = loc {
                        self.deferred_ui = Some(DeferredUiAction::OpenTerminalHere(wp));
                    }
                }
                _ => {}
            },
            PopupKind::BreadcrumbChildren(locs) => {
                if cmd >= IDM_BASE_BREAD_CHILD {
                    let idx = (cmd - IDM_BASE_BREAD_CHILD) as usize;
                    if let Some(loc) = locs.get(idx).cloned() {
                        self.start_navigation(self.active_tab, loc, None, None);
                    }
                }
            }
            PopupKind::ColumnHeader {
                clicked_col,
                quick_cols,
            } => {
                let total_rows = self
                    .active_tab()
                    .committed
                    .as_ref()
                    .map(|v| v.ordered_indices.len())
                    .unwrap_or(0);
                if cmd == IDM_COL_SIZE_ONE {
                    if let Some(ci) = clicked_col
                        && let Some(canon) = self
                            .listview
                            .column_at(ci)
                            .map(|c| c.canonical_name.clone())
                        && let Some(w_dip) =
                            self.listview
                                .auto_size_column_dip(ci, total_rows, self.dpi.dpi)
                    {
                        self.settings.column_widths_dip.insert(canon, w_dip);
                        match self.listview.column_at(ci).map(|c| &c.kind) {
                            Some(ActiveColumnKind::Builtin(BuiltinColumn::Name)) => {
                                self.settings.col_widths_dip[0] = w_dip;
                            }
                            Some(ActiveColumnKind::Builtin(BuiltinColumn::DateModified)) => {
                                self.settings.col_widths_dip[1] = w_dip;
                            }
                            Some(ActiveColumnKind::Builtin(BuiltinColumn::Type)) => {
                                self.settings.col_widths_dip[2] = w_dip;
                            }
                            Some(ActiveColumnKind::Builtin(BuiltinColumn::Size)) => {
                                self.settings.col_widths_dip[3] = w_dip;
                            }
                            _ => {}
                        }
                        self.dirty_settings.col_widths_dip = true;
                        self.request_settings_save();
                        self.layout_children();
                    }
                } else if cmd == IDM_COL_SIZE_ALL {
                    let fitted = self
                        .listview
                        .auto_size_all_columns_dip(total_rows, self.dpi.dpi);
                    for (idx, (canon, w_dip)) in fitted.into_iter().enumerate() {
                        self.settings.column_widths_dip.insert(canon, w_dip);
                        if let Some(col) = self.listview.column_at(idx) {
                            match col.kind {
                                ActiveColumnKind::Builtin(BuiltinColumn::Name) => {
                                    self.settings.col_widths_dip[0] = w_dip;
                                }
                                ActiveColumnKind::Builtin(BuiltinColumn::DateModified) => {
                                    self.settings.col_widths_dip[1] = w_dip;
                                }
                                ActiveColumnKind::Builtin(BuiltinColumn::Type) => {
                                    self.settings.col_widths_dip[2] = w_dip;
                                }
                                ActiveColumnKind::Builtin(BuiltinColumn::Size) => {
                                    self.settings.col_widths_dip[3] = w_dip;
                                }
                                _ => {}
                            }
                        }
                    }
                    self.dirty_settings.col_widths_dip = true;
                    self.request_settings_save();
                    self.layout_children();
                } else if cmd == IDM_COL_MORE {
                    self.deferred_ui = Some(DeferredUiAction::ShowChooseDetails);
                } else if cmd >= IDM_COL_TOGGLE_BASE {
                    let idx = (cmd - IDM_COL_TOGGLE_BASE) as usize;
                    if let Some(canon) = quick_cols.get(idx) {
                        let mut cols = self.settings.effective_details_columns();
                        if let Some(pos) = cols.iter().position(|c| c.eq_ignore_ascii_case(canon)) {
                            if pos > 0 {
                                cols.remove(pos);
                            }
                        } else {
                            cols.push(canon.clone());
                        }
                        self.apply_details_columns(cols);
                    }
                }
            }
            PopupKind::RightDrag(payload) => match cmd {
                IDM_DRAG_COPY => {
                    self.dispatch_transfer(
                        payload.sources,
                        payload.dest,
                        false,
                        payload.data_object,
                    );
                }
                IDM_DRAG_MOVE => {
                    self.dispatch_transfer(
                        payload.sources,
                        payload.dest,
                        true,
                        payload.data_object,
                    );
                }
                IDM_DRAG_LINK => {
                    self.perform_link_drop(&payload.sources, &payload.dest);
                }
                _ => {}
            },
        }
    }

    fn dispatch_menu_id(&mut self, cmd: u32) {
        match cmd {
            IDM_CMD_NEWFOLDER => self.execute_command(Command::NewFolder),
            IDM_CMD_NEW_TEXT_FILE => self.execute_command(Command::NewTextFile),
            IDM_CMD_CUT => self.execute_command(Command::Cut),
            IDM_CMD_COPY => self.execute_command(Command::Copy),
            IDM_CMD_PASTE => self.execute_command(Command::Paste),
            IDM_CMD_PASTE_INTO => self.execute_command(Command::PasteIntoFolder),
            IDM_CMD_PASTE_SHORTCUT => self.execute_command(Command::PasteShortcut),
            IDM_CMD_CREATE_SHORTCUT => self.execute_command(Command::CreateShortcut),
            IDM_CMD_RENAME => self.execute_command(Command::Rename),
            IDM_CMD_MULTI_RENAME => self.execute_command(Command::MultiRename),
            IDM_CMD_DELETE => {
                let cmd = if is_key_down(VK_SHIFT.0 as i32) {
                    Command::DeletePermanent
                } else {
                    Command::DeleteRecycle
                };
                self.execute_command(cmd);
            }
            IDM_CMD_REFRESH => self.execute_command(Command::Refresh),
            IDM_CMD_FORWARD => self.execute_command(Command::Forward),
            IDM_CMD_OPEN => self.execute_command(Command::OpenFocused),
            IDM_CMD_OPEN_TAB => self.execute_command(Command::OpenFocusedFolderInNewTab),
            IDM_CMD_OPEN_WIN => self.execute_command(Command::OpenFocusedFolderInNewWindow),
            IDM_CMD_PIN => self.execute_command(Command::TogglePinCurrentOrFocused),
            IDM_CMD_PIN_FOCUSED => self.toggle_pin_focused_folder(),
            IDM_CMD_COPYPATH => self.execute_command(Command::CopyAsPath),
            IDM_CMD_COPY_NAMES => self.execute_command(Command::CopyNames),
            IDM_CMD_QUICK_DUPLICATE => self.execute_command(Command::QuickDuplicate),
            IDM_CMD_UNDO => self.execute_command(Command::Undo),
            IDM_CMD_REDO => self.execute_command(Command::Redo),
            IDM_CMD_PROPS => self.execute_command(Command::Properties),
            IDM_CMD_WIN_PROPS => self.execute_command(Command::WindowsProperties),
            IDM_CMD_SHELL_MORE => self.execute_command(Command::ShellMoreOptions),
            IDM_CMD_RUN => self.execute_command(Command::RunFile),
            IDM_CMD_RUN_AS_ADMIN => self.execute_command(Command::RunAsAdmin),
            IDM_CMD_DISCONNECT_DRIVE => self.execute_command(Command::DisconnectDrive),
            IDM_CMD_RECYCLE_BIN_PROPS => self.execute_command(Command::OpenRecycleBinProperties),
            IDM_CMD_FOLDER_SIZES => self.execute_command(Command::ComputeFolderSizes),
            IDM_CMD_INVERT_SEL => self.execute_command(Command::InvertSelection),
            IDM_CMD_SELECT_PATTERN => self.execute_command(Command::SelectByPattern),
            IDM_CMD_LIGHTPAD => self.execute_command(Command::OpenInLightPad),
            IDM_CMD_LIGHTFRAME => self.execute_command(Command::OpenInLightFrame),
            IDM_CMD_LP_CONFIG => self.execute_command(Command::ConfigureLightPad),
            IDM_CMD_LF_CONFIG => self.execute_command(Command::ConfigureLightFrame),
            IDM_CMD_DEFAULT_EXPLORER => self.execute_command(Command::ConfigureDefaultExplorer),
            IDM_CMD_EVERYTHING => self.execute_command(Command::OpenInEverything),
            IDM_CMD_EV_CHOOSE => self.execute_command(Command::ConfigureEverything),
            IDM_CMD_UPDATE_CHECK => self.execute_command(Command::CheckForUpdates),
            IDM_CMD_UPDATE_INSTALL => self.execute_command(Command::InstallUpdate),
            IDM_CMD_CHANNEL_STABLE => {
                self.execute_command(Command::SetUpdateChannel(UpdateChannel::Stable))
            }
            IDM_CMD_CHANNEL_PREVIEW => {
                self.execute_command(Command::SetUpdateChannel(UpdateChannel::Preview))
            }
            IDM_CMD_ABOUT => self.execute_command(Command::About),
            IDM_CMD_MOVE_TO => self.execute_command(Command::MoveSelectedTo),
            IDM_CMD_COPY_TO => self.execute_command(Command::CopySelectedTo),
            IDM_CMD_OPEN_WITH => self.execute_command(Command::OpenWithDialog),
            IDM_CMD_COPY_REL_PATH => self.execute_command(Command::CopyRelativePath),
            IDM_CMD_OPEN_TERMINAL => self.execute_command(Command::OpenTerminalHere),
            IDM_CMD_SHOW_EXPLORER => self.execute_command(Command::ShowInExplorer),
            IDM_CMD_OPEN_FILE_LOCATION => self.execute_command(Command::OpenFileLocation),
            IDM_CMD_RECYCLE_RESTORE => self.execute_command(Command::RestoreSelectedFromRecycle),
            IDM_CMD_RECYCLE_RESTORE_ALL => self.execute_command(Command::RestoreAllFromRecycle),
            IDM_CMD_RECYCLE_DELETE => self.execute_command(Command::DeleteSelectedFromRecycle),
            IDM_CMD_RECYCLE_EMPTY => self.execute_command(Command::EmptyRecycleBin),
            IDM_CMD_QUICKLOOK => self.execute_command(Command::ToggleQuickLook),
            IDM_CMD_COMPRESS_ZIP => self.execute_command(Command::CompressToZip),
            IDM_CMD_COMPRESS_7Z => self.execute_command(Command::CompressTo7z),
            IDM_CMD_EXTRACT_HERE => self.execute_command(Command::ExtractHere),
            IDM_CMD_EXTRACT_SUBFOLDER => self.execute_command(Command::ExtractToSubfolder),
            IDM_CMD_EXTRACT_TO => self.execute_command(Command::ExtractToFolder),
            IDM_SORT_NAME => self.execute_command(Command::SortBy(SortColumn::Name)),
            IDM_SORT_DATE => self.execute_command(Command::SortBy(SortColumn::DateModified)),
            IDM_SORT_TYPE => self.execute_command(Command::SortBy(SortColumn::Type)),
            IDM_SORT_SIZE => self.execute_command(Command::SortBy(SortColumn::Size)),
            IDM_SORT_CREATED => self.execute_command(Command::SortBy(SortColumn::DateCreated)),
            IDM_SORT_ACCESSED => self.execute_command(Command::SortBy(SortColumn::DateAccessed)),
            IDM_SORT_ATTRS => self.execute_command(Command::SortBy(SortColumn::Attributes)),
            IDM_SORT_EXT => self.execute_command(Command::SortBy(SortColumn::Extension)),
            IDM_SORT_FOLDER => self.execute_command(Command::SortBy(SortColumn::Folder)),
            IDM_SORT_ASC => self.set_sort_direction(SortDirection::Ascending),
            IDM_SORT_DESC => self.set_sort_direction(SortDirection::Descending),
            IDM_VIEW_HIDDEN => self.execute_command(Command::ToggleHidden),
            IDM_VIEW_PROTECTED_OS => self.execute_command(Command::ToggleProtectedSystem),
            IDM_VIEW_SYNC_TREE => self.execute_command(Command::SyncTreeToFolder),
            IDM_VIEW_CONFIRM_RECYCLE => {
                self.settings.confirm_recycle_delete = !self.settings.confirm_recycle_delete;
                self.dirty_settings.confirm_recycle_delete = true;
                self.request_settings_save();
            }
            IDM_VIEW_REOPEN_TABS => {
                self.settings.reopen_previous_tabs = !self.settings.reopen_previous_tabs;
                self.dirty_settings.session_tabs = true;
                self.request_settings_save();
            }
            IDM_VIEW_COMPACT => self.execute_command(Command::ToggleCompactRows),
            IDM_VIEW_DETAILS => {
                self.execute_command(Command::SetFolderView(FolderViewMode::Detailed))
            }
            IDM_VIEW_LIST => self.execute_command(Command::SetFolderView(FolderViewMode::List)),
            IDM_VIEW_SMALL => {
                self.execute_command(Command::SetFolderView(FolderViewMode::SmallIcons))
            }
            IDM_VIEW_THUMBS => {
                self.execute_command(Command::SetFolderView(FolderViewMode::Thumbnails))
            }
            IDM_CMD_EJECT => {
                if let Some((_, path)) = self.focused_row_target() {
                    self.queue_eject(path);
                }
            }
            IDM_RECENT_OP_CLEAR => {
                self.recent_ops.clear();
            }
            IDM_CMD_COMMAND_PALETTE => {
                self.execute_command(Command::OpenCommandPalette);
            }
            id if (IDM_RECENT_OP_BASE..IDM_RECENT_OP_BASE + MAX_RECENT_OP_HISTORY as u32)
                .contains(&id) =>
            {
                let idx = (id - IDM_RECENT_OP_BASE) as usize;
                if let Some(rec) = self.recent_ops.get(idx).cloned() {
                    if !rec.has_issues
                        && let Some((dest_dir, keys)) = rec.reveal_target
                    {
                        self.reveal_transfer_targets(dest_dir, keys);
                    } else {
                        self.deferred_ui = Some(DeferredUiAction::ShowRecentOpDetail {
                            summary: rec.summary,
                            detail: rec.detail,
                            reveal_target: rec.reveal_target,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    fn apply_filter_text(&mut self, text: String) {
        let (use_regex, search_subfolders, tid, nav_gen) = {
            let tab = self.active_tab();
            (
                tab.search_regex,
                tab.search_subfolders,
                tab.tab_id,
                tab.nav_gen,
            )
        };

        let query = match CompiledQuery::compile(&text, use_regex) {
            Ok(q) => q,
            Err(err) => {
                self.jobs.cancel_search(tid);
                let tab = self.active_tab_mut();
                tab.saved_filter = text;
                tab.search_gen = tab.search_gen.wrapping_add(1);
                tab.search_in_progress = false;
                tab.search_error = Some(err);
                tab.search_error_is_regex = true;
                self.refresh_chrome_and_overlays();
                return;
            }
        };

        // Subfolder search path (only for filesystem directories with a non-empty query).
        if search_subfolders {
            if !query.is_empty()
                && let Some(root_dir) = self.active_tab().visible_location().as_fs_path().cloned()
            {
                let idx = self.active_tab;
                if self.tabs[idx].saved_base_view.is_none()
                    && !self.tabs[idx].is_showing_search_results()
                {
                    self.read_active_list_state();
                }
                let (search_gen, show_hidden) = {
                    let tab = self.active_tab_mut();
                    tab.saved_filter = text.clone();
                    tab.search_error = None;
                    tab.search_error_is_regex = false;
                    if tab.saved_base_view.is_none()
                        && let Some(ref view) = tab.committed
                        && !view.snapshot.is_recursive_search()
                    {
                        tab.saved_base_view = Some(view.clone());
                    }
                    tab.search_gen = tab.search_gen.wrapping_add(1);
                    tab.search_in_progress = true;
                    tab.search_backend = None;
                    tab.search_total_matches = None;
                    tab.search_dirs_scanned = None;
                    tab.search_truncated = false;
                    (tab.search_gen, tab.saved_show_hidden)
                };
                self.jobs.request_search(SearchTask {
                    tab_id: tid,
                    nav_gen,
                    search_gen,
                    root_dir,
                    query,
                    show_hidden,
                    show_protected_system: self.settings.show_protected_system,
                    use_everything: self.settings.search_use_everything_index,
                    everything_mode: self.settings.everything_mode,
                    limits: self.limits,
                });
                self.refresh_chrome_and_overlays();
                return;
            }

            // Empty query in subfolder mode: cancel active search & restore base folder view cleanly.
            self.jobs.cancel_search(tid);
            let tab = self.active_tab_mut();
            tab.search_gen = tab.search_gen.wrapping_add(1);
            tab.search_in_progress = false;
            tab.search_backend = None;
            tab.search_total_matches = None;
            tab.search_dirs_scanned = None;
            tab.search_truncated = false;
            tab.search_error = None;
            tab.search_error_is_regex = false;
            if let Some(mut base) = tab.saved_base_view.take() {
                base.show_hidden = tab.saved_show_hidden;
                base.sort = if tab.saved_sort.column == SortColumn::Folder {
                    SortSpec::default()
                } else {
                    tab.saved_sort
                };
                tab.committed = Some(base);
                // The list control still shows the search results.
                self.sync_active_view_to_listview(true, false);
            } else if tab.is_showing_search_results() {
                // Base view was evicted from InactiveViewCache under memory pressure: reload base folder.
                let loc = tab.logical_location.clone();
                let cur_h = tab.history_cursor;
                let active = self.active_tab;
                self.tabs[active].saved_filter = text;
                self.start_navigation(active, loc, None, cur_h);
                return;
            }
        } else {
            // Current-folder mode: cancel any running subfolder search and restore base folder snapshot if active.
            self.jobs.cancel_search(tid);
            let tab = self.active_tab_mut();
            tab.search_gen = tab.search_gen.wrapping_add(1);
            tab.search_in_progress = false;
            tab.search_backend = None;
            tab.search_total_matches = None;
            tab.search_dirs_scanned = None;
            tab.search_truncated = false;
            tab.search_error = None;
            tab.search_error_is_regex = false;
            if let Some(mut base) = tab.saved_base_view.take() {
                base.show_hidden = tab.saved_show_hidden;
                base.sort = if tab.saved_sort.column == SortColumn::Folder {
                    SortSpec::default()
                } else {
                    tab.saved_sort
                };
                tab.committed = Some(base);
                // The list control still shows the search results.
                self.sync_active_view_to_listview(true, false);
            } else if tab.is_showing_search_results() {
                let loc = tab.logical_location.clone();
                let cur_h = tab.history_cursor;
                let active = self.active_tab;
                self.tabs[active].saved_filter = text;
                self.start_navigation(active, loc, None, cur_h);
                return;
            }
        }

        // The folder may have changed while search results were on screen.
        let restored_stale = self
            .active_tab_mut()
            .committed
            .as_mut()
            .is_some_and(|v| std::mem::take(&mut v.is_dirty));
        let mut fast_painted: Option<(u64, u64, usize)> = None;
        {
            let WindowInner {
                ref mut tabs,
                active_tab,
                ref metrics,
                ref jobs,
                ref mut proj_pending,
                ..
            } = *self;
            let tab = &mut tabs[active_tab];
            tab.saved_filter = text.clone();
            tab.search_error = None;
            let show_protected = self.settings.show_protected_system;
            if let Some(ref mut view) = tab.committed {
                if !text.is_empty() {
                    view.top_anchor_key = None;
                    view.keep_focused_visible = true;
                }
                view.filter_text = text;
                tab.view_rev += 1;
                let rev = tab.view_rev;
                let nav_gen = tab.nav_gen;
                let tid = tab.tab_id;
                if let Some(m) = metrics {
                    m.record("filter_start", Some(tid), Some(nav_gen), None, None);
                }
                let (sh, sort) = (view.show_hidden, view.sort);
                // The counts of visible items must be for the same settings as the cached rows.
                let counts_fit = view
                    .stats
                    .made_for
                    .as_ref()
                    .is_some_and(|m| m.show_hidden == sh && m.show_protected == show_protected);
                let fsizes = self.folder_sizes.get(&tid);
                let unfiltered = ProjectionInputs::new(
                    &CompiledQuery::empty(),
                    sh,
                    show_protected,
                    sort,
                    fsizes,
                );
                if let Some((ref cached_for, ref base_idx)) = view.base_sorted
                    && *cached_for == unfiltered
                    && counts_fit
                {
                    let made_for = ProjectionInputs::new(&query, sh, show_protected, sort, fsizes);
                    if should_filter_cached_inline(base_idx.len(), &query, view.selected_keys.len())
                    {
                        let new_indices =
                            filter_sorted_indices_query(&view.snapshot, base_idx, &query);
                        view.ordered_indices = new_indices;
                        view.stats.matched_count = view.ordered_indices.len();
                        view.stats.made_for = Some(made_for);
                        prune_selected_keys_to_visible(
                            &view.snapshot,
                            &view.ordered_indices,
                            view.stats.total_visible,
                            false,
                            &mut view.selected_keys,
                        );
                        if view.focused_key.is_none() && !view.ordered_indices.is_empty() {
                            let ei = view.ordered_indices[0] as usize;
                            view.focused_key = Some(view.snapshot.entry_key(ei));
                        }
                        fast_painted = Some((tid, nav_gen, view.ordered_indices.len()));
                    } else {
                        let snap = Arc::clone(&view.snapshot);
                        let base_arc = Arc::clone(base_idx);
                        let base_stats = ProjectionStats {
                            made_for: Some(made_for),
                            ..view.stats.clone()
                        };
                        *proj_pending = true;
                        jobs.request_cached_filter_projection(
                            tid,
                            nav_gen,
                            rev,
                            snap,
                            query,
                            base_arc,
                            base_stats,
                            sh,
                            show_protected,
                            sort,
                        );
                    }
                } else {
                    let snap = Arc::clone(&view.snapshot);
                    *proj_pending = true;
                    let fsizes = self.folder_sizes.get(&tid).cloned().map(Arc::new);
                    jobs.request_projection_with_context(
                        tid,
                        nav_gen,
                        rev,
                        snap,
                        query,
                        sh,
                        show_protected,
                        sort,
                        fsizes,
                        None,
                    );
                }
            }
        }
        if let Some((tid, nav_gen, count)) = fast_painted {
            self.proj_pending = false;
            self.sync_active_view_to_listview(true, false);
            self.refresh_chrome_and_overlays();
            announce_accessibility(self.hwnd);
            self.pending_sync.force_update_window = true;
            if let Some(ref m) = self.metrics {
                m.record(
                    "final_sorted_paint",
                    Some(tid),
                    Some(nav_gen),
                    Some(count),
                    None,
                );
            }
            self.arm_bench_exit_if_needed();
        } else {
            self.refresh_chrome_and_overlays();
        }
        if restored_stale {
            self.active_folder_changed(false);
        }
    }

    fn capture_window_placement(&mut self) {
        if !self.placement_ready || self.bench_exit_after_settled_ms.is_some() {
            return;
        }
        if !unsafe { IsWindow(Some(self.hwnd)).as_bool() } {
            return;
        }
        let maximized = unsafe { IsZoomed(self.hwnd).as_bool() };
        let minimized = unsafe { IsIconic(self.hwnd).as_bool() };
        if !maximized && !minimized {
            let mut rc = RECT::default();
            if unsafe { GetWindowRect(self.hwnd, &mut rc) }.is_ok()
                && rc.right > rc.left
                && rc.bottom > rc.top
            {
                let dip_w = self.dpi.dip_width(rc.right - rc.left);
                let dip_h = self.dpi.dip_width(rc.bottom - rc.top);
                self.settings.placement.x = rc.left;
                self.settings.placement.y = rc.top;
                self.settings.placement.width = dip_w.max(480);
                self.settings.placement.height = dip_h.max(306);
                self.settings.placement.maximized = false;
                self.dirty_settings.placement = true;
            }
        } else {
            let mut wp = WINDOWPLACEMENT {
                length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            if unsafe { GetWindowPlacement(self.hwnd, &mut wp) }.is_ok() {
                self.settings.placement.maximized = if maximized {
                    true
                } else {
                    (wp.flags.0 & WPF_RESTORETOMAXIMIZED.0) != 0
                };
                if self.settings.placement.x == i32::MIN {
                    let rc = wp.rcNormalPosition;
                    if rc.right > rc.left && rc.bottom > rc.top {
                        let dip_w = self.dpi.dip_width(rc.right - rc.left);
                        let dip_h = self.dpi.dip_width(rc.bottom - rc.top);
                        self.settings.placement.x = rc.left;
                        self.settings.placement.y = rc.top;
                        self.settings.placement.width = dip_w.max(480);
                        self.settings.placement.height = dip_h.max(306);
                    }
                }
                self.dirty_settings.placement = true;
            }
        }
    }

    fn request_settings_save(&mut self) {
        if self.bench_exit_after_settled_ms.is_some()
            || self.settings_saver.is_none()
            || self.settings_save_posted
            || !self.dirty_settings.any()
        {
            return;
        }
        let posted = unsafe {
            PostMessageW(Some(self.hwnd), WM_APP_SAVE_SETTINGS, WPARAM(0), LPARAM(0)).is_ok()
        };
        if posted {
            self.settings_save_posted = true;
        }
    }

    fn run_next_bench_action(&mut self) {
        if self.bench_cursor >= self.bench_actions.len() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), IDT_BENCH_STEP);
            }
            return;
        }
        let act = self.bench_actions[self.bench_cursor].clone();
        self.bench_cursor += 1;
        if let Some(path) = act.strip_prefix("nav:") {
            let loc = Location::FsPath(WidePath::from_str_lossless(path));
            self.start_navigation(self.active_tab, loc, None, None);
        } else if let Some(path) = act.strip_prefix("newtab:") {
            let loc = Location::FsPath(WidePath::from_str_lossless(path));
            self.open_tab(loc, true);
        } else if let Some(idx_str) = act.strip_prefix("switchtab:") {
            if let Ok(idx) = idx_str.parse::<usize>() {
                self.switch_to_tab(idx);
            }
        } else if act == "closetab" {
            self.close_tab(self.active_tab);
        } else if let Some(q) = act.strip_prefix("filter:") {
            self.suppress_edit_change = true;
            set_window_text_str(self.edit_filter, q);
            self.suppress_edit_change = false;
            self.apply_filter_text(q.to_string());
        } else if act == "cancel" {
            self.execute_command(Command::CancelPending);
        } else if act == "wait_settled" {
            let settled = self.active_tab().pending.is_none()
                && !self.proj_pending
                && self.refresh.is_none()
                && self
                    .active_tab()
                    .committed
                    .as_ref()
                    .is_none_or(|c| !c.is_streaming);
            if !settled {
                self.bench_cursor -= 1;
            }
        } else if let Some(label) = act.strip_prefix("mark:") {
            if let Some(ref m) = self.metrics {
                m.record("bench_mark", None, None, None, Some(label));
            }
        } else if act == "noop" {
        } else if act == "quit" {
            if let Some(ref m) = self.metrics {
                m.record("bench_quit_start", None, None, None, None);
            }
            unsafe {
                let _ = KillTimer(Some(self.hwnd), IDT_BENCH_STEP);
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn paint_chrome(&self) {
        let mut ps = PAINTSTRUCT::default();
        let hdc = unsafe { BeginPaint(self.hwnd, &mut ps) };
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        let w = (rc.right - rc.left).max(1);
        let h = (rc.bottom - rc.top).max(1);

        self.paint_chrome_buffered(hdc, &ps.rcPaint, w, h);
        unsafe {
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    /// Paint the part `area` of the window, through a bitmap of that size to avoid flicker.
    fn paint_chrome_buffered(&self, hdc: HDC, area: &RECT, w: i32, h: i32) {
        let (area_w, area_h) = (area.right - area.left, area.bottom - area.top);
        if area_w <= 0 || area_h <= 0 {
            return;
        }
        unsafe {
            let mem_dc = CreateCompatibleDC(Some(hdc));
            let bitmap = if mem_dc.is_invalid() {
                HBITMAP::default()
            } else {
                CreateCompatibleBitmap(hdc, area_w, area_h)
            };
            if bitmap.is_invalid() {
                self.paint_chrome_onto(hdc, w, h);
            } else {
                let old_bitmap = SelectObject(mem_dc, HGDIOBJ(bitmap.0));
                let _ = SetViewportOrgEx(mem_dc, -area.left, -area.top, None);
                self.paint_chrome_onto(mem_dc, w, h);
                let (x, y) = (area.left, area.top);
                let _ = BitBlt(hdc, x, y, area_w, area_h, Some(mem_dc), x, y, SRCCOPY);
                let _ = SelectObject(mem_dc, old_bitmap);
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
            }
            if !mem_dc.is_invalid() {
                let _ = DeleteDC(mem_dc);
            }
        }
    }

    fn paint_chrome_onto(&self, hdc: HDC, w: i32, h: i32) {
        let d = self.dpi;
        let p = &self.theme.palette;

        let drive_free_bytes = self
            .active_tab()
            .visible_location()
            .as_fs_path()
            .and_then(|wp| {
                self.drives
                    .iter()
                    .find(|dr| same_drive_letter(wp, &dr.root))
                    .and_then(|dr| dr.free_bytes)
            });
        let status_ctx = StatusBarContext {
            notice: if self.refresh.as_ref().is_some_and(|r| r.show_status) {
                Some("Refreshing… Press Esc to stop.")
            } else if self.is_opening_shortcut() {
                Some("Opening the shortcut… Press Esc to stop.")
            } else {
                self.status_banner_notice.as_deref()
            },
            drive_free_bytes,
            hidden_shown: self.settings.show_hidden,
        };
        self.chrome.paint_with_status(
            hdc,
            w,
            h,
            &d,
            &self.theme,
            self.active_tab(),
            self.address_editing,
            &self.active_tab().saved_filter,
            self.hover_target.as_ref(),
            status_ctx,
        );

        unsafe {
            // Divider between TreeView and ListView
            if self.splitter_rect.right > self.splitter_rect.left {
                FillRect(hdc, &self.splitter_rect, self.theme.brush_tree);
                let line = RECT {
                    left: self.splitter_rect.right - 1,
                    top: self.splitter_rect.top,
                    right: self.splitter_rect.right,
                    bottom: self.splitter_rect.bottom,
                };
                FillRect(hdc, &line, self.theme.brush_divider);
            }

            // Content overlay surface when ListView and ThisPcView are both hidden
            if !self.list_view_intended_visible && !self.this_pc_intended_visible {
                FillRect(hdc, &self.list_rect, self.theme.brush_page);
                let tab = self.active_tab();
                let (title, sub) = if let Some(ref pend) = tab.pending
                    && pend.show_overlay
                {
                    (
                        format!("Opening {}…", pend.target.title_name()),
                        "You can switch tabs or go back while this folder opens.".to_string(),
                    )
                } else if let Some(ref err) = tab.error {
                    (err.title.clone(), err.detail.clone())
                } else if let Some(ref serr) = tab.search_error {
                    let heading = if tab.search_error_is_regex {
                        "Invalid regular expression"
                    } else {
                        "Search failed"
                    };
                    (heading.to_string(), serr.clone())
                } else if tab.search_in_progress
                    && tab
                        .committed
                        .as_ref()
                        .is_none_or(|c| c.ordered_indices.is_empty())
                {
                    let title = match tab.search_backend {
                        Some(SearchBackend::Everything) => {
                            "Searching subfolders (Everything)…".to_string()
                        }
                        _ => "Searching subfolders…".to_string(),
                    };
                    (
                        title,
                        "You can keep typing, switch tabs, or cancel at any time.".to_string(),
                    )
                } else if let Some(ref c) = tab.committed
                    && c.ordered_indices.is_empty()
                    && !c.is_streaming
                {
                    if c.snapshot.is_recursive_search() {
                        (
                            format!(
                                "No matching items in subfolders of {}.",
                                c.location.title_name()
                            ),
                            "Try another query or clear the filter.".to_string(),
                        )
                    } else if !c.filter_text.is_empty() {
                        let ev_hint = if self.everything_available == Some(true) {
                            "Search subfolders or open this folder in Everything (Ctrl+Shift+F)."
                        } else {
                            "Try searching subfolders, another name, or clearing the filter."
                        };
                        (
                            format!("No matching names in {}.", c.location.title_name()),
                            ev_hint.to_string(),
                        )
                    } else if c.stats.hidden_only_count > 0 {
                        (
                            "This folder only contains hidden items.".to_string(),
                            "Enable Show hidden items in View to see them.".to_string(),
                        )
                    } else if matches!(c.location, Location::RecycleBin) {
                        ("Recycle Bin is empty.".to_string(), String::new())
                    } else if matches!(c.location, Location::Archive { .. }) {
                        ("This archive folder is empty.".to_string(), String::new())
                    } else {
                        ("This folder is empty.".to_string(), String::new())
                    }
                } else {
                    (String::new(), String::new())
                };

                if !title.is_empty() {
                    SetBkMode(hdc, TRANSPARENT);
                    SelectObject(hdc, HGDIOBJ(self.theme.font_title.0));
                    SetTextColor(hdc, p.text);
                    let mut trc = RECT {
                        left: self.list_rect.left + d.scale(24),
                        top: self.list_rect.top + d.scale(24),
                        right: self.list_rect.right - d.scale(24),
                        bottom: self.list_rect.top + d.scale(52),
                    };
                    let mut tw: Vec<u16> = title.encode_utf16().collect();
                    DrawTextW(
                        hdc,
                        &mut tw,
                        &mut trc,
                        DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
                    );

                    if !sub.is_empty() {
                        SelectObject(hdc, HGDIOBJ(self.theme.font_body.0));
                        SetTextColor(hdc, p.secondary);
                        let mut src = RECT {
                            left: self.list_rect.left + d.scale(24),
                            top: self.list_rect.top + d.scale(54),
                            right: self.list_rect.right - d.scale(24),
                            bottom: self.list_rect.top + d.scale(80),
                        };
                        let mut sw: Vec<u16> = sub.encode_utf16().collect();
                        DrawTextW(
                            hdc,
                            &mut sw,
                            &mut src,
                            DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
                        );
                    }
                }
            }
        }
    }
}

fn new_tab_default_location() -> Location {
    Location::ThisPc
}

fn resolve_startup_location(explicit: Option<Location>) -> Location {
    if let Some(loc) = explicit {
        return loc;
    }
    if let Some(dl) = default_startup_downloads() {
        return Location::FsPath(dl);
    }
    if let Some(prof) = default_user_profile() {
        return Location::FsPath(prof);
    }
    Location::ThisPc
}

fn launch_new_window_at(loc: &Location) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut cmd = std::process::Command::new(exe);
    match loc {
        Location::FsPath(wp) => {
            cmd.arg(wp.to_os_string());
        }
        Location::RecycleBin => {
            cmd.arg("Recycle Bin");
        }
        Location::Archive { archive, .. } => {
            if let Some(parent) = archive.parent() {
                cmd.arg(parent.to_os_string());
            }
        }
        Location::ThisPc => {}
    }
    let _ = cmd.spawn();
}

fn pick_exe_dialog(owner: HWND, title: &str) -> Option<String> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        let opts = dialog.GetOptions().ok()?;
        dialog.SetOptions(opts | FOS_FILEMUSTEXIST).ok()?;
        let title_w: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
        let _ = dialog.SetTitle(PCWSTR(title_w.as_ptr()));
        if dialog.Show(Some(owner)).is_err() {
            return None;
        }
        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = WidePath::from_slice(pwstr.as_wide()).to_string_lossy();
        CoTaskMemFree(Some(pwstr.0 as *const _));
        Some(s)
    }
}

fn pick_everything_exe(owner: HWND) -> Option<String> {
    pick_exe_dialog(owner, "Locate Everything.exe")
}

fn pick_folder_dialog(owner: HWND, title: &str) -> Option<WidePath> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        let opts = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)
            .ok()?;
        let title_w: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
        let _ = dialog.SetTitle(PCWSTR(title_w.as_ptr()));
        if dialog.Show(Some(owner)).is_err() {
            return None;
        }
        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let wp = WidePath::from_slice(pwstr.as_wide());
        CoTaskMemFree(Some(pwstr.0 as *const _));
        Some(wp)
    }
}

fn copy_unicode_text_to_clipboard(owner: HWND, text: &str) {
    let _ = clipboard_copy_unicode_text(owner, text);
}

/// Speaks the toolbar button that the keyboard focus has moved to.
fn announce_focused_chrome_button(state: &RefCell<WindowInner>) {
    let (hwnd, button) = {
        let Ok(inner) = state.try_borrow() else {
            return;
        };
        let button = inner
            .focused_chrome_idx
            .and_then(|idx| inner.chrome.buttons.get(idx).cloned());
        (inner.hwnd, button)
    };
    if let Some(button) = button {
        announce(hwnd, || format_chrome_button_accessible_name(&button));
    }
}

fn announce_accessibility(hwnd: HWND) {
    unsafe {
        NotifyWinEvent(EVENT_OBJECT_NAMECHANGE_ID, hwnd, OBJID_CLIENT_ID, 0);
    }
}

fn split_parent_and_leaf(path: &str) -> (Option<String>, &str) {
    let trimmed = path.trim_end_matches(['\\', '/']);
    let Some(pos) = trimmed.rfind(['\\', '/']) else {
        return (None, trimmed);
    };
    let parent_raw = &trimmed[..pos];
    let leaf = &trimmed[pos + 1..];
    if leaf.is_empty() {
        return (None, path);
    }
    let parent = if parent_raw.len() == 2 && parent_raw.as_bytes()[1] == b':' {
        format!("{parent_raw}\\")
    } else if parent_raw.is_empty() {
        "\\".to_string()
    } else {
        parent_raw.to_string()
    };
    (Some(parent), leaf)
}

/// Whether an item failed because Windows denied access, whatever the system language. Transfers
/// report a plain Win32 code or an HRESULT, and the shell has codes of its own.
fn is_access_denied(status: ItemStatus) -> bool {
    use windows::Win32::Foundation::{E_ACCESSDENIED, ERROR_ACCESS_DENIED};
    use windows::Win32::UI::Shell::{
        COPYENGINE_E_ACCESS_DENIED_DEST, COPYENGINE_E_ACCESS_DENIED_SRC,
        COPYENGINE_E_REQUIRES_ELEVATION,
    };
    let ItemStatus::Failed(code) = status else {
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

/// The sources to try again as administrator. Matched by path, because outcomes can be in another
/// order than the sources. Items that are done, were skipped or cancelled, or failed for another
/// reason are left out, and so is a path that also has any such outcome.
fn access_denied_sources(sources: &[WidePath], outcomes: &[ItemOutcome]) -> Vec<WidePath> {
    if !outcomes.iter().any(|o| is_access_denied(o.status)) {
        return Vec::new();
    }
    let mut denied: HashMap<String, bool> = HashMap::new();
    for o in outcomes {
        let path = normalize_conflict_path(&WidePath::from_str_lossless(&o.source));
        *denied.entry(path).or_insert(true) &= is_access_denied(o.status);
    }
    sources
        .iter()
        .filter(|s| denied.get(&normalize_conflict_path(s)) == Some(&true))
        .cloned()
        .collect()
}

/// `error` is the first error of the operation, so with other problems it may be about an item that
/// is not retried.
fn elevated_retry_detail(denied: usize, others: usize, error: Option<&str>) -> String {
    match error {
        Some(error) if others == 0 => error.to_string(),
        _ => {
            let mut detail = format!("Access was denied for {denied} item(s).");
            if others > 0 {
                detail.push_str(&format!(
                    " {others} other item(s) were not completed and will not be retried; see \
                     Recent operations."
                ));
            }
            detail
        }
    }
}

fn format_operation_summary(
    res: &crate::shell::ops_sta::WriteResult,
) -> (
    String,
    String,
    String,
    Option<String>,
    MessageIcon,
    Option<String>,
) {
    let mut ok = 0usize;
    let mut skip = 0usize;
    let mut cancel = 0usize;
    let mut fail = 0usize;
    let mut unk = 0usize;
    for out in &res.outcomes {
        match out.status {
            ItemStatus::Completed => ok += 1,
            ItemStatus::Skipped => skip += 1,
            ItemStatus::Cancelled => cancel += 1,
            ItemStatus::Failed(_) => fail += 1,
            ItemStatus::Unknown => unk += 1,
        }
    }

    let title = match res.verb {
        WriteVerb::PermanentDelete => "Delete Summary",
        WriteVerb::RestoreRecycle => "Restore from Recycle Bin",
        WriteVerb::DeleteFromRecycle => "Delete from Recycle Bin",
        WriteVerb::EmptyRecycleBin => "Empty Recycle Bin",
        WriteVerb::CompressZip => "Compress to ZIP",
        WriteVerb::Compress7z => "Compress to 7z",
        WriteVerb::ExtractArchive => "Extract Archive",
        _ => "Operation Summary",
    }
    .to_string();

    let verb_label = match res.verb {
        WriteVerb::PermanentDelete | WriteVerb::Recycle | WriteVerb::DeleteFromRecycle => "Delete",
        WriteVerb::Copy => "Copy",
        WriteVerb::Move => "Move",
        WriteVerb::RestoreRecycle => "Restore",
        WriteVerb::EmptyRecycleBin => "Empty Recycle Bin",
        WriteVerb::CompressZip | WriteVerb::Compress7z => "Compression",
        WriteVerb::ExtractArchive => "Extraction",
        WriteVerb::Rename => "Rename",
        WriteVerb::RemoveFolder => "Remove folder",
    };

    // The shell reported success but no item in the bin, as after a delete the user approved in
    // the shell's own warning. With an error message, `Unknown` means "never processed" instead.
    let deleted_for_good =
        res.verb == WriteVerb::Recycle && unk > 0 && fail == 0 && res.error_message.is_none();

    let heading = if res.aborted {
        format!("{verb_label} cancelled")
    } else if deleted_for_good {
        "Deleted without a Recycle Bin copy".to_string()
    } else if fail > 0 || unk > 0 {
        if ok > 0 {
            format!("{verb_label} completed with errors")
        } else {
            format!("{verb_label} failed")
        }
    } else {
        format!("{verb_label} completed with skipped items")
    };

    let icon = if fail > 0 || (unk > 0 && !deleted_for_good) {
        MessageIcon::Error
    } else if res.aborted || skip > 0 || deleted_for_good {
        MessageIcon::Warning
    } else {
        MessageIcon::Info
    };

    let mut stat_parts: Vec<String> = Vec::new();
    if ok > 0 {
        stat_parts.push(format!("{ok} completed"));
    }
    if skip > 0 {
        stat_parts.push(format!("{skip} skipped"));
    }
    if cancel > 0 {
        stat_parts.push(format!("{cancel} cancelled"));
    }
    if fail > 0 {
        stat_parts.push(format!("{fail} failed"));
    }
    if deleted_for_good {
        stat_parts.push(format!("{unk} not in the Recycle Bin"));
    } else if unk > 0 {
        stat_parts.push(format!("{unk} unknown"));
    }

    let err_line = res.error_message.as_deref().map(str::trim).filter(|em| {
        !em.is_empty()
            && !(res.aborted
                && (em.eq_ignore_ascii_case("Operation cancelled.")
                    || em.eq_ignore_ascii_case("Operation cancelled")))
    });

    let mut body_lines: Vec<String> = Vec::new();
    if !stat_parts.is_empty() {
        body_lines.push(stat_parts.join("  •  "));
    } else if err_line.is_none() {
        body_lines.push("No items were processed.".to_string());
    }
    if let Some(em) = err_line {
        body_lines.push(em.to_string());
    }

    let mut affected: Vec<&crate::shell::ops_sta::ItemOutcome> = res
        .outcomes
        .iter()
        .filter(|o| o.status != ItemStatus::Completed && !o.source.is_empty())
        .collect();
    affected.sort_by_key(|o| match o.status {
        ItemStatus::Failed(_) => 0u8,
        ItemStatus::Skipped => 1u8,
        ItemStatus::Unknown => 2u8,
        ItemStatus::Cancelled => 3u8,
        ItemStatus::Completed => 4u8,
    });

    let status_label = |s: ItemStatus| -> &'static str {
        match s {
            ItemStatus::Failed(_) => "Failed",
            ItemStatus::Skipped => "Skipped",
            ItemStatus::Cancelled => "Cancelled",
            ItemStatus::Unknown if deleted_for_good => "Not in the Recycle Bin",
            ItemStatus::Unknown => "Unknown",
            ItemStatus::Completed => "Completed",
        }
    };

    let shared_parent = if affected.is_empty() {
        None
    } else {
        let first_parent = split_parent_and_leaf(&affected[0].source).0;
        first_parent.filter(|fp| {
            !fp.is_empty()
                && affected
                    .iter()
                    .all(|o| split_parent_and_leaf(&o.source).0.as_deref() == Some(fp.as_str()))
        })
    };

    if let Some(ref parent) = shared_parent {
        body_lines.push(format!("Folder: {parent}"));
    }

    let details = if affected.is_empty() {
        None
    } else {
        const MAX_SHOWN: usize = 50;
        let mut lines: Vec<String> = affected
            .iter()
            .take(MAX_SHOWN)
            .map(|o| {
                let display_item = if shared_parent.is_some() {
                    split_parent_and_leaf(&o.source).1
                } else {
                    o.source.as_str()
                };
                format!("{display_item} — {}", status_label(o.status))
            })
            .collect();
        if affected.len() > MAX_SHOWN {
            lines.push(format!("... and {} more items", affected.len() - MAX_SHOWN));
        }
        Some(lines.join("\n"))
    };
    let child_problems = res.child_problems.describe();
    let details = match (details, &child_problems) {
        (Some(items), Some(inside)) => Some(format!("{items}\n\n{inside}")),
        (items, inside) => items.or_else(|| inside.clone()),
    };

    let copy_text = if !affected.is_empty() || err_line.is_some() {
        let mut copy_lines = vec![heading.clone()];
        if !stat_parts.is_empty() {
            copy_lines.push(stat_parts.join(" | "));
        }
        if let Some(em) = err_line {
            copy_lines.push(em.to_string());
        }
        if !affected.is_empty() {
            copy_lines.push(String::new());
            copy_lines.push("Affected items:".to_string());
            for o in &affected {
                copy_lines.push(format!("{} — {}", o.source, status_label(o.status)));
            }
        }
        if let Some(inside) = &child_problems {
            copy_lines.push(String::new());
            copy_lines.extend(inside.lines().map(str::to_string));
        }
        Some(copy_lines.join("\r\n"))
    } else {
        None
    };

    (
        title,
        heading,
        body_lines.join("\n"),
        details,
        icon,
        copy_text,
    )
}

fn show_info_box(owner: HWND, palette: &Palette, title: &str, msg: &str, copy_text: Option<&str>) {
    let opts = MessageDialogOptions {
        title,
        heading: None,
        body: msg,
        details: None,
        icon: MessageIcon::Info,
        buttons: MessageButtons::Ok,
        default_button: MessageResult::Ok,
        copy_text,
    };
    let _ = show_message_dialog_palette(owner, palette, &opts);
}

fn button_menu_pt(hwnd: HWND, chrome: &ChromeLayout, target: ChromeTarget) -> POINT {
    if let Some(b) = chrome.buttons.iter().find(|b| b.target == target) {
        client_pt_to_screen(hwnd, b.rect.left, b.rect.bottom)
    } else {
        client_pt_to_screen(hwnd, 40, 120)
    }
}

fn client_pt_to_screen(hwnd: HWND, x: i32, y: i32) -> POINT {
    let mut pt = POINT { x, y };
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut pt);
    }
    pt
}

const WM_SETFONT_MSG: u32 = 0x0030;

fn configure_inline_edit_metrics(hwnd_edit: HWND, font: HFONT) {
    unsafe {
        SendMessageW(
            hwnd_edit,
            WM_SETFONT_MSG,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(0)),
        );
        SendMessageW(
            hwnd_edit,
            EM_SETMARGINS_MSG,
            Some(WPARAM(EC_LEFTMARGIN | EC_RIGHTMARGIN)),
            Some(LPARAM(0)),
        );
    }
}

fn measure_font_height(hwnd: HWND, font: HFONT) -> i32 {
    unsafe {
        let hdc = GetDC(Some(hwnd));
        if hdc.is_invalid() {
            return 16;
        }
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let mut tm = TEXTMETRICW::default();
        let ok = GetTextMetricsW(hdc, &mut tm).as_bool();
        if !old.is_invalid() {
            SelectObject(hdc, old);
        }
        let _ = ReleaseDC(Some(hwnd), hdc);
        if ok { tm.tmHeight.max(1) } else { 16 }
    }
}

fn compute_inline_rename_rect(
    list_rect: RECT,
    cell_rc: RECT,
    text_h: i32,
    border_y: i32,
    header_h: i32,
    view_mode: FolderViewMode,
    dpi: &DpiMetrics,
) -> RECT {
    let cell_h = (cell_rc.bottom - cell_rc.top).max(1);
    let edit_h = (text_h + 2 * border_y + 2).min(cell_h.max(text_h + 2 * border_y));
    let raw_top = if view_mode == FolderViewMode::Thumbnails {
        list_rect.top + cell_rc.top
    } else {
        list_rect.top + cell_rc.top + (cell_h - edit_h) / 2
    };
    let min_top = list_rect.top + header_h.max(0);
    let max_top = (list_rect.bottom - edit_h).max(min_top);
    let top = raw_top.clamp(min_top, max_top);
    let left = (list_rect.left + cell_rc.left).max(list_rect.left);
    let max_w = (list_rect.right - left - dpi.scale(2)).max(dpi.scale(32));
    let width = (cell_rc.right - cell_rc.left)
        .max(dpi.scale(160))
        .min(max_w);
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + edit_h,
    }
}

fn create_btn(parent: HWND, hinst: HINSTANCE, id: usize, text: &str) -> HWND {
    let cls: Vec<u16> = "BUTTON\0".encode_utf16().collect();
    let txt: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls.as_ptr()),
            PCWSTR(txt.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_CLIPSIBLINGS,
            0,
            0,
            60,
            28,
            Some(parent),
            Some(HMENU(id as *mut _)),
            Some(hinst),
            None,
        )
        .expect("CreateWindowExW BUTTON")
    }
}

fn create_edit(parent: HWND, hinst: HINSTANCE, id: usize, is_filter: bool) -> HWND {
    let cls: Vec<u16> = "EDIT\0".encode_utf16().collect();
    let style = WS_CHILD
        | WS_VISIBLE
        | WS_TABSTOP
        | WS_CLIPSIBLINGS
        | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(0x80); // ES_AUTOHSCROLL
    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls.as_ptr()),
            PCWSTR::null(),
            style,
            0,
            0,
            120,
            24,
            Some(parent),
            Some(HMENU(id as *mut _)),
            Some(hinst),
            None,
        )
        .expect("CreateWindowExW EDIT")
    };
    if is_filter {
        let cue: Vec<u16> = "Filter names here\0".encode_utf16().collect();
        unsafe {
            SendMessageW(
                hwnd,
                0x1501,
                Some(WPARAM(1)),
                Some(LPARAM(cue.as_ptr() as isize)),
            );
        }
    }
    hwnd
}

fn create_inline_edit(parent: HWND, hinst: HINSTANCE, id: usize) -> HWND {
    let cls: Vec<u16> = "EDIT\0".encode_utf16().collect();
    let style = WS_CHILD
        | WS_BORDER
        | WS_TABSTOP
        | WS_CLIPSIBLINGS
        | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(0x80); // ES_AUTOHSCROLL
    unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls.as_ptr()),
            PCWSTR::null(),
            style,
            0,
            0,
            160,
            24,
            Some(parent),
            Some(HMENU(id as *mut _)),
            Some(hinst),
            None,
        )
        .expect("CreateWindowExW inline EDIT")
    }
}

fn create_tooltip(parent: HWND, hinst: HINSTANCE) -> HWND {
    let cls: Vec<u16> = unsafe { TOOLTIPS_CLASSW.as_wide() }
        .iter()
        .copied()
        .chain(Some(0))
        .collect();
    unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST,
            PCWSTR(cls.as_ptr()),
            PCWSTR::null(),
            windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(0x01 | 0x02), // TTS_ALWAYSTIP | TTS_NOPREFIX
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            Some(parent),
            None,
            Some(hinst),
            None,
        )
        .unwrap_or_default()
    }
}

fn move_hwnd(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            x,
            y,
            w.max(1),
            h.max(1),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

fn show_hwnd(hwnd: HWND, visible: bool) {
    unsafe {
        let _ = ShowWindow(
            hwnd,
            if visible {
                windows::Win32::UI::WindowsAndMessaging::SW_SHOW
            } else {
                windows::Win32::UI::WindowsAndMessaging::SW_HIDE
            },
        );
    }
}

fn is_hwnd_visible(hwnd: HWND) -> bool {
    unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd).as_bool() }
}

fn is_key_down(vk: i32) -> bool {
    unsafe { (GetKeyState(vk) as u16 & 0x8000) != 0 }
}

fn is_key_toggled(vk: i32) -> bool {
    unsafe { (GetKeyState(vk) as u16 & 0x0001) != 0 }
}

fn is_permanent_delete_key(vk: u16, lparam: LPARAM, shift_down: bool, numlock_on: bool) -> bool {
    if vk != VK_DELETE.0 {
        return false;
    }
    if shift_down {
        return true;
    }
    let scan = ((lparam.0 >> 16) & 0xFF) as u8;
    let extended = ((lparam.0 >> 24) & 1) != 0;
    numlock_on && !extended && scan == 0x53
}

fn set_window_text_str(hwnd: HWND, s: &str) {
    let w: Vec<u16> = s.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(w.as_ptr()));
    }
}

fn get_window_text_string(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len as usize + 1];
    let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..copied.max(0) as usize])
}

fn is_restorable_child_hwnd(hwnd_main: HWND, h: HWND) -> bool {
    !h.0.is_null()
        && unsafe {
            IsWindow(Some(h)).as_bool()
                && IsChild(hwnd_main, h).as_bool()
                && is_hwnd_visible(h)
                && IsWindowEnabled(h).as_bool()
        }
}

fn should_remember_focused_child(focus: HWND, hwnd_main: HWND, is_child: bool) -> Option<HWND> {
    if !focus.0.is_null() && focus != hwnd_main && is_child {
        Some(focus)
    } else {
        None
    }
}

fn resolve_restore_focus_target<F>(
    saved: Option<HWND>,
    focused_chrome_idx: Option<usize>,
    hwnd_main: HWND,
    active_list_hwnd: HWND,
    is_restorable_child: F,
) -> HWND
where
    F: Fn(HWND) -> bool,
{
    if focused_chrome_idx.is_some() {
        return hwnd_main;
    }
    if let Some(candidate) = saved
        && candidate != hwnd_main
        && is_restorable_child(candidate)
    {
        return candidate;
    }
    active_list_hwnd
}

fn restore_focus_if_main_focused(state: &Rc<RefCell<WindowInner>>) {
    let target = {
        let Ok(inner) = state.try_borrow() else {
            return;
        };
        if inner.in_modal_prompt
            || inner.focused_chrome_idx.is_some()
            || inner.inline_mode.is_some()
            || inner.address_editing
        {
            return;
        }
        if unsafe { GetForegroundWindow() } != inner.hwnd {
            return;
        }
        let foc = unsafe { GetFocus() };
        if foc != inner.hwnd && !foc.0.is_null() {
            return;
        }
        inner.compute_restore_focus_target()
    };
    if let Some(target_hwnd) = target {
        unsafe {
            let _ = SetFocus(Some(target_hwnd));
            let _ = InvalidateRect(Some(target_hwnd), None, false);
        }
    }
}

fn build_delete_confirm_options<'a>(title: &'a str, body: &'a str) -> MessageDialogOptions<'a> {
    MessageDialogOptions {
        title,
        heading: None,
        body,
        details: None,
        icon: MessageIcon::Warning,
        buttons: MessageButtons::YesNo,
        default_button: MessageResult::Yes,
        copy_text: None,
    }
}

/// This question appears by itself while the user may be typing, so Enter must not delete.
fn apply_recycle_veto<'a>(opts: &mut MessageDialogOptions<'a>, veto: &'a RecycleVetoPrompt) {
    opts.default_button = MessageResult::No;
    opts.details = veto.details.as_deref();
}

/// Tells the sources of finished moves and clears the cuts that are used up. Not while the state is
/// borrowed: both can call into other programs, and those back into this window.
fn finish_pasted_cuts(state: &Rc<RefCell<WindowInner>>) {
    let (hwnd, cuts) = {
        let mut inner = state.borrow_mut();
        (inner.hwnd, std::mem::take(&mut inner.moved_cuts))
    };
    for cut in cuts {
        if let Some(source) = cut.source {
            notify_ole_paste_succeeded(&source, DROPEFFECT_MOVE.0);
        }
        if let Some(clipboard) = cut.clipboard {
            clear_pasted_cut(hwnd, clipboard);
        }
    }
}

/// Marks that a dialog or menu is open. One can open over another, for example a question of a
/// running transfer, so the end of the guard brings back what was there before it.
struct ModalPromptGuard<'a> {
    state: &'a Rc<RefCell<WindowInner>>,
    was_in_prompt: bool,
}

impl<'a> ModalPromptGuard<'a> {
    fn enter(state: &'a Rc<RefCell<WindowInner>>) -> Self {
        let was_in_prompt = {
            let mut inner = state.borrow_mut();
            inner.remember_current_focus_child();
            std::mem::replace(&mut inner.in_modal_prompt, true)
        };
        Self {
            state,
            was_in_prompt,
        }
    }
}

impl Drop for ModalPromptGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.state.try_borrow_mut() {
            inner.in_modal_prompt = self.was_in_prompt;
        }
    }
}

fn drain_deferred_ui(state: &Rc<RefCell<WindowInner>>) {
    flush_win_sync(state);
    let mut ran_any = false;
    loop {
        // Borrowed means that a control sent a notification from inside one of our own calls to
        // it. Such a notification cannot have queued anything, and the code that made the call
        // drains the queue itself.
        let Ok(mut inner) = state.try_borrow_mut() else {
            break;
        };
        let Some(action) = inner.deferred_ui.take() else {
            break;
        };
        drop(inner);
        ran_any = true;
        let hwnd = state.borrow().hwnd;
        match action {
            DeferredUiAction::PopupMenu {
                items,
                pt,
                kind,
                pin_path,
            } => {
                let _guard = ModalPromptGuard::enter(state);
                let (palette, dpi) = {
                    let inner = state.borrow();
                    (inner.theme.palette, inner.dpi.dpi)
                };
                unsafe {
                    let _ = SetForegroundWindow(hwnd);
                }
                let cmd = show_popup_menu(hwnd, pt, &items, palette, dpi);
                unsafe {
                    let _ = PostMessageW(Some(hwnd), 0, WPARAM(0), LPARAM(0));
                }
                drop(_guard);
                state
                    .borrow_mut()
                    .dispatch_popup_command(kind, cmd, pin_path);
            }
            DeferredUiAction::MessageInfo { title, msg } => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                show_info_box(hwnd, &palette, &title, &msg, None);
            }
            DeferredUiAction::MessageInfoCopyable {
                title,
                msg,
                copy_text,
            } => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                show_info_box(hwnd, &palette, &title, &msg, Some(&copy_text));
            }
            DeferredUiAction::MessageError { title, msg } => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let opts = MessageDialogOptions {
                    title: &title,
                    heading: None,
                    body: &msg,
                    details: None,
                    icon: MessageIcon::Error,
                    buttons: MessageButtons::Ok,
                    default_button: MessageResult::Ok,
                    copy_text: None,
                };
                let _ = show_message_dialog_palette(hwnd, &palette, &opts);
            }
            DeferredUiAction::OperationSummary {
                title,
                heading,
                body,
                details,
                icon,
                copy_text,
            } => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let opts = MessageDialogOptions {
                    title: &title,
                    heading: Some(&heading),
                    body: &body,
                    details: details.as_deref(),
                    icon,
                    buttons: MessageButtons::Ok,
                    default_button: MessageResult::Ok,
                    copy_text: copy_text.as_deref(),
                };
                let _ = show_message_dialog_palette(hwnd, &palette, &opts);
            }
            DeferredUiAction::ConfirmRecycle {
                sources,
                folder_name,
            } => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let desc = if sources.len() == 1 {
                    format!("'{}'", sources[0].display_name())
                } else {
                    format!("{} selected items", sources.len())
                };
                let prompt = format!(
                    "Move {desc} in \"{folder_name}\" to the Recycle Bin?\n\nYou can restore items from the Recycle Bin later."
                );
                let opts = build_delete_confirm_options("Confirm Delete", &prompt);
                let res = show_message_dialog_palette(hwnd, &palette, &opts);
                drop(_guard);
                if res == MessageResult::Yes {
                    let mut inner = state.borrow_mut();
                    let hwnd_main = inner.hwnd;
                    let sources_meta = sources.clone();
                    let ops = inner.ensure_ops_sta();
                    match ops.submit(WriteVerb::Recycle, sources, None, false, hwnd_main) {
                        Ok(op_id) => {
                            inner.pending_op_meta.insert(
                                op_id,
                                PendingOpMeta {
                                    sources: sources_meta,
                                    dest: None,
                                    suppress_undo: false,
                                    undo_transition: None,
                                    kept_selection: None,
                                },
                            );
                            if let Some(ref tw) = inner.transfer_win {
                                tw.set_queued_count(ops.queued_count());
                            }
                            inner.refresh_chrome_only();
                            unsafe {
                                SetTimer(Some(hwnd_main), IDT_TRANSFER_SHOW, 180, None);
                            }
                        }
                        Err(e) => {
                            inner.deferred_ui = Some(DeferredUiAction::MessageError {
                                title: "Delete".to_string(),
                                msg: e.message(),
                            });
                        }
                    }
                }
            }
            DeferredUiAction::ConfirmPermanentDelete {
                sources,
                folder_name,
                reason,
                veto,
            } => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let desc = if sources.len() == 1 {
                    format!("'{}'", sources[0].display_name())
                } else {
                    format!("{} selected items", sources.len())
                };
                let prompt = if let Some(ref veto) = veto {
                    veto.body.clone()
                } else if let Some(why) = reason {
                    format!(
                        "{why}\n\nPermanently delete {desc} in \"{folder_name}\" instead? This cannot be undone."
                    )
                } else {
                    format!(
                        "Permanently delete {desc} in \"{folder_name}\"?\n\nThis skips the Recycle Bin and cannot be undone."
                    )
                };
                let mut opts = build_delete_confirm_options("Confirm Permanent Delete", &prompt);
                if let Some(ref veto) = veto {
                    apply_recycle_veto(&mut opts, veto);
                }
                let res = show_message_dialog_palette(hwnd, &palette, &opts);
                drop(_guard);
                if res == MessageResult::Yes {
                    let mut inner = state.borrow_mut();
                    let hwnd_main = inner.hwnd;
                    let sources_meta = sources.clone();
                    let ops = inner.ensure_ops_sta();
                    let submitted = match veto {
                        Some(v) => ops.submit_confirmed_delete(sources, v.identities, hwnd_main),
                        None => {
                            ops.submit(WriteVerb::PermanentDelete, sources, None, false, hwnd_main)
                        }
                    };
                    match submitted {
                        Ok(op_id) => {
                            inner.pending_op_meta.insert(
                                op_id,
                                PendingOpMeta {
                                    sources: sources_meta,
                                    dest: None,
                                    suppress_undo: false,
                                    undo_transition: None,
                                    kept_selection: None,
                                },
                            );
                            if let Some(ref tw) = inner.transfer_win {
                                tw.set_queued_count(ops.queued_count());
                            }
                            inner.refresh_chrome_only();
                            unsafe {
                                SetTimer(Some(hwnd_main), IDT_TRANSFER_SHOW, 180, None);
                            }
                        }
                        Err(e) => {
                            inner.deferred_ui = Some(DeferredUiAction::MessageError {
                                title: "Permanent Delete".to_string(),
                                msg: e.message(),
                            });
                        }
                    }
                }
            }
            DeferredUiAction::ConfirmExtRename {
                dir,
                old_name_u16,
                new_name,
                expected_id,
            } => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let opts = MessageDialogOptions {
                    title: "Rename",
                    heading: None,
                    body: "If you change a file name extension, the file might become unusable.\n\nAre you sure you want to change it?",
                    details: None,
                    icon: MessageIcon::Warning,
                    buttons: MessageButtons::YesNo,
                    default_button: MessageResult::No,
                    copy_text: None,
                };
                let res = show_message_dialog_palette(hwnd, &palette, &opts);
                drop(_guard);
                if res == MessageResult::Yes {
                    state
                        .borrow_mut()
                        .finish_rename(&dir, &old_name_u16, &new_name, expected_id);
                }
            }
            DeferredUiAction::ConfirmCloseWhileBusy => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let opts = MessageDialogOptions {
                    title: "File operation in progress",
                    heading: None,
                    body: "A file operation is still running.\n\nPress OK to request cancellation and wait for shutdown, or Cancel to keep the window open.",
                    details: None,
                    icon: MessageIcon::Warning,
                    buttons: MessageButtons::OkCancel,
                    default_button: MessageResult::Cancel,
                    copy_text: None,
                };
                let res = show_message_dialog_palette(hwnd, &palette, &opts);
                drop(_guard);
                if res == MessageResult::Ok {
                    let mut inner = state.borrow_mut();
                    if let Some(ref ops) = inner.ops_sta {
                        ops.request_cancel();
                    }
                    inner.close_after_ops = true;
                }
            }
            DeferredUiAction::StartDrag(sources) => {
                let _guard = ModalPromptGuard::enter(state);
                start_shell_drag(&sources);
            }
            DeferredUiAction::ShowChooseDetails => {
                let _guard = ModalPromptGuard::enter(state);
                let (palette, catalog, current_cols) = {
                    let mut inner = state.borrow_mut();
                    if !inner.column_catalog_loaded {
                        inner.column_catalog = enumerate_os_column_descriptors();
                        inner.column_catalog_loaded = true;
                    }
                    (
                        inner.theme.palette,
                        inner.column_catalog.clone(),
                        inner.settings.effective_details_columns(),
                    )
                };
                let chosen = show_choose_details_dialog(hwnd, &palette, &catalog, &current_cols);
                drop(_guard);
                if let Some(new_cols) = chosen {
                    state.borrow_mut().apply_details_columns(new_cols);
                    flush_win_sync(state);
                }
            }
            DeferredUiAction::ReorderDetailsColumns(new_cols) => {
                state.borrow_mut().apply_details_columns(new_cols);
                flush_win_sync(state);
            }
            DeferredUiAction::PickEverythingExe => {
                let _guard = ModalPromptGuard::enter(state);
                if let Some(p) = pick_everything_exe(hwnd) {
                    drop(_guard);
                    let mut inner = state.borrow_mut();
                    inner.settings.everything_mode = EverythingMode::Custom;
                    inner.settings.everything_custom_path = p;
                    inner.dirty_settings.everything = true;
                    inner.everything_available = None;
                    inner.companion_icons.invalidate(AppIconSlot::Everything);
                    inner.request_settings_save();
                }
            }
            DeferredUiAction::PickCompanionExe(app) => {
                let _guard = ModalPromptGuard::enter(state);
                let title = format!("Locate {} executable", app.display_name());
                if let Some(p) = pick_exe_dialog(hwnd, &title) {
                    drop(_guard);
                    let mut inner = state.borrow_mut();
                    match app {
                        CompanionApp::LightPad => {
                            inner.settings.lightpad_mode = EverythingMode::Custom;
                            inner.settings.lightpad_custom_path = p;
                            inner.lightpad_available = None;
                            inner.companion_icons.invalidate(AppIconSlot::LightPad);
                        }
                        CompanionApp::LightFrame => {
                            inner.settings.lightframe_mode = EverythingMode::Custom;
                            inner.settings.lightframe_custom_path = p;
                            inner.lightframe_available = None;
                            inner.companion_icons.invalidate(AppIconSlot::LightFrame);
                        }
                    }
                    inner.dirty_settings.companions = true;
                    inner.request_settings_save();
                }
            }
            DeferredUiAction::ShowProperties(path) => {
                let _guard = ModalPromptGuard::enter(state);
                let (palette, lp_avail, lf_avail, probes) = {
                    let mut inner = state.borrow_mut();
                    let lp = inner.is_companion_available(CompanionApp::LightPad);
                    let lf = inner.is_companion_available(CompanionApp::LightFrame);
                    (inner.theme.palette, lp, lf, inner.jobs.path_probes())
                };
                let action_res =
                    show_properties_dialog(hwnd, &path, &palette, lp_avail, lf_avail, &probes);
                drop(_guard);
                match action_res {
                    PropertiesDialogAction::OpenInLightPad => {
                        let (mode, custom) = {
                            let inner = state.borrow();
                            (
                                inner.settings.lightpad_mode,
                                inner.settings.lightpad_custom_path.clone(),
                            )
                        };
                        if let Err(err) = launch_companion(
                            CompanionApp::LightPad,
                            mode,
                            &custom,
                            std::slice::from_ref(&path),
                        ) {
                            state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                                title: "LightPad".to_string(),
                                msg: err,
                            });
                        }
                    }
                    PropertiesDialogAction::OpenInLightFrame => {
                        let (mode, custom) = {
                            let inner = state.borrow();
                            (
                                inner.settings.lightframe_mode,
                                inner.settings.lightframe_custom_path.clone(),
                            )
                        };
                        if let Err(err) = launch_companion(
                            CompanionApp::LightFrame,
                            mode,
                            &custom,
                            std::slice::from_ref(&path),
                        ) {
                            state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                                title: "LightFrame".to_string(),
                                msg: err,
                            });
                        }
                    }
                    PropertiesDialogAction::OpenWindowsProperties => {
                        if let Err(err) = open_shell_properties(hwnd, &path) {
                            state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                                title: "Windows Properties".to_string(),
                                msg: err,
                            });
                        }
                    }
                    PropertiesDialogAction::Closed => {}
                }
            }
            DeferredUiAction::ShowPropertiesMulti(paths) => {
                let _guard = ModalPromptGuard::enter(state);
                let res = open_multi_shell_properties(hwnd, &paths);
                drop(_guard);
                if let Err(err) = res {
                    state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Properties".to_string(),
                        msg: err,
                    });
                }
            }
            DeferredUiAction::ShowDriveProperties(path) => {
                let _guard = ModalPromptGuard::enter(state);
                let res = open_shell_properties(hwnd, &path);
                drop(_guard);
                if let Err(err) = res {
                    state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Properties".to_string(),
                        msg: err,
                    });
                }
            }
            DeferredUiAction::ShowRecycleItemProperties(meta) => {
                // First try O(1) direct ParseDisplayName lookup (never enumerates Recycle Bin).
                // If unsupported, dispatch the enumeration fallback to a background STA worker so
                // the UI thread never blocks on large Recycle Bins.
                let _guard = ModalPromptGuard::enter(state);
                let direct = try_open_recycle_item_properties_direct(hwnd, &meta);
                drop(_guard);
                if direct.is_err() {
                    let owner_raw = hwnd.0 as isize;
                    let _ = std::thread::Builder::new()
                        .name("lc-rb-props".into())
                        .spawn(move || {
                            let _ =
                                open_recycle_item_properties_sta(HWND(owner_raw as *mut _), &meta);
                        });
                }
            }
            DeferredUiAction::ShowRecycleBinProperties => {
                let _guard = ModalPromptGuard::enter(state);
                let res = open_recycle_bin_properties(hwnd);
                drop(_guard);
                if let Err(err) = res {
                    state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Recycle Bin Properties".to_string(),
                        msg: err,
                    });
                }
            }
            DeferredUiAction::OpenShellMoreOptions { paths, pt } => {
                let _guard = ModalPromptGuard::enter(state);
                let res = open_shell_context_menu(hwnd, &paths, pt.x, pt.y);
                drop(_guard);
                if let Err(err) = res {
                    state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "More options".to_string(),
                        msg: err,
                    });
                }
            }
            DeferredUiAction::RunAsAdmin(path) => {
                let _guard = ModalPromptGuard::enter(state);
                let res = run_as_administrator(hwnd, &path);
                drop(_guard);
                if let Err(err) = res {
                    state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Run as administrator".to_string(),
                        msg: err,
                    });
                }
            }
            DeferredUiAction::DisconnectDrive(root) => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let prompt = format!(
                    "Disconnect mapped network drive \"{}\"?",
                    root.display_name()
                );
                let opts = MessageDialogOptions {
                    title: "Disconnect Network Drive",
                    heading: None,
                    body: &prompt,
                    details: None,
                    icon: MessageIcon::Warning,
                    buttons: MessageButtons::YesNo,
                    default_button: MessageResult::No,
                    copy_text: None,
                };
                let res = show_message_dialog_palette(hwnd, &palette, &opts);
                drop(_guard);
                if res == MessageResult::Yes {
                    match disconnect_network_drive(&root) {
                        Ok(()) => {
                            let mut inner = state.borrow_mut();
                            inner.status_banner_notice =
                                Some(format!("Disconnected {}.", root.display_name()));
                            inner.maybe_refresh_drives(true);
                            if inner
                                .active_tab()
                                .visible_location()
                                .as_fs_path()
                                .is_some_and(|p| same_drive_letter(p, &root))
                            {
                                let active = inner.active_tab;
                                inner.start_navigation(active, Location::ThisPc, None, None);
                            }
                            inner.pending_sync.repaint_main = true;
                        }
                        Err(msg) => {
                            state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                                title: "Disconnect Network Drive".to_string(),
                                msg,
                            });
                        }
                    }
                }
            }
            DeferredUiAction::ConfirmUpdate(info) => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let accepted = show_update_dialog(hwnd, &info, &palette);
                drop(_guard);
                if accepted {
                    state.borrow_mut().start_update_install(info);
                }
            }
            DeferredUiAction::ResolveTransferConflict(ctrl, prompt) => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let decision = show_conflict_dialog(hwnd, &prompt, &palette);
                drop(_guard);
                ctrl.resolve_conflict(decision);
            }
            DeferredUiAction::ResolveLockedFile(ctrl, prompt) => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                if let Some(shortage) = prompt.shortage {
                    let body = format!(
                        "The files need about {}, but only {} is free there.\nFree up some space and choose Try Again, or continue until the space runs out.",
                        format_transfer_bytes(shortage.needed),
                        format_transfer_bytes(shortage.free)
                    );
                    let details = format!("Destination: {}", prompt.path);
                    let opts = MessageDialogOptions {
                        title: "Not Enough Space",
                        heading: Some("The files may not fit at the destination"),
                        body: &body,
                        details: Some(&details),
                        icon: MessageIcon::Warning,
                        buttons: MessageButtons::RetryContinueCancel,
                        default_button: MessageResult::Retry,
                        copy_text: None,
                    };
                    let res = show_message_dialog_palette(hwnd, &palette, &opts);
                    drop(_guard);
                    ctrl.resolve_locked_file(match res {
                        MessageResult::Retry => LockedFileResolution::Retry,
                        MessageResult::Skip => LockedFileResolution::Skip,
                        _ => LockedFileResolution::Cancel,
                    });
                    continue;
                }
                let heading = if prompt.locking_processes.is_empty() {
                    "This file is currently in use"
                } else {
                    "This file is open in another app"
                };
                let body = if prompt.locking_processes.is_empty() {
                    format!(
                        "{}\nClose any app using this file and choose Try Again, or skip it.",
                        prompt.error_message
                    )
                } else {
                    "Close the app below and choose Try Again, or skip this file.".to_string()
                };
                let mut detail_lines = vec![format!("File: {}", prompt.file_name)];
                if let (Some(parent), _) = split_parent_and_leaf(&prompt.path) {
                    detail_lines.push(format!("Folder: {parent}"));
                }
                if prompt.locking_processes.len() == 1 {
                    detail_lines.push(format!("Open in: {}", prompt.locking_processes[0]));
                } else if !prompt.locking_processes.is_empty() {
                    detail_lines.push("Open in:".to_string());
                    for proc_name in &prompt.locking_processes {
                        detail_lines.push(format!("  {proc_name}"));
                    }
                }
                let details = detail_lines.join("\n");
                let opts = MessageDialogOptions {
                    title: "File in Use",
                    heading: Some(heading),
                    body: &body,
                    details: Some(&details),
                    icon: MessageIcon::Warning,
                    buttons: MessageButtons::RetrySkipAllCancel,
                    default_button: MessageResult::Retry,
                    copy_text: None,
                };
                let res = show_message_dialog_palette(hwnd, &palette, &opts);
                drop(_guard);
                let resolution = match res {
                    MessageResult::Retry => LockedFileResolution::Retry,
                    MessageResult::Skip => LockedFileResolution::Skip,
                    MessageResult::SkipAll => LockedFileResolution::SkipAll,
                    _ => LockedFileResolution::Cancel,
                };
                ctrl.resolve_locked_file(resolution);
            }
            DeferredUiAction::ConfirmElevatedRetry {
                verb,
                sources,
                dest,
                detail,
            } => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let body = format!(
                    "Administrator permission is required to complete this operation.\n\n{detail}\n\nRetry as Administrator?"
                );
                let opts = MessageDialogOptions {
                    title: "Permission Required",
                    heading: Some("Administrator permission required"),
                    body: &body,
                    details: None,
                    icon: MessageIcon::Warning,
                    buttons: MessageButtons::YesNo,
                    default_button: MessageResult::Yes,
                    copy_text: None,
                };
                let res = show_message_dialog_palette(hwnd, &palette, &opts);
                drop(_guard);
                if res == MessageResult::Yes {
                    let _guard2 = ModalPromptGuard::enter(state);
                    let elev_res = execute_elevated_file_op(hwnd, verb, &sources, dest.as_ref());
                    drop(_guard2);
                    state.borrow_mut().finish_elevated_op(verb, elev_res);
                }
            }
            DeferredUiAction::MultiRename {
                dir,
                items,
                existing_names,
            } => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let name_path = |item: &MultiRenameItem| {
                    dir.join_child(&item.name.encode_utf16().collect::<Vec<u16>>())
                };
                let chosen = ChosenItems::read(items.iter().map(name_path).collect());
                let planned = show_multi_rename_dialog(hwnd, &palette, &items, &existing_names);
                drop(_guard);
                if let Some(pairs) = planned
                    && !pairs.is_empty()
                {
                    state
                        .borrow_mut()
                        .dispatch_multi_rename(&dir, &pairs, chosen);
                }
            }
            DeferredUiAction::SelectByPattern => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let pat = show_text_input_modal(
                    hwnd,
                    &palette,
                    "Select by Pattern",
                    "Enter wildcard or filter pattern (e.g. *.png;*.jpg, >10MB, dir:):",
                    "*.*",
                    false,
                );
                drop(_guard);
                if let Some(p) = pat {
                    state.borrow_mut().apply_select_by_pattern(&p);
                }
            }
            DeferredUiAction::OpenQuickLook {
                target,
                is_dir,
                label,
            } => {
                let (palette, probes) = {
                    let inner = state.borrow();
                    (inner.theme.palette, inner.jobs.path_probes())
                };
                match QuickLookWindow::create(hwnd, palette, probes) {
                    Ok(ql) => {
                        ql.show_item(&target, is_dir, label);
                        let prev = {
                            let mut inner = state.borrow_mut();
                            inner.quicklook.replace(ql)
                        };
                        if let Some(old_ql) = prev {
                            old_ql.close();
                        }
                    }
                    Err(msg) => {
                        state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                            title: "Quick Look".to_string(),
                            msg,
                        });
                    }
                }
            }
            DeferredUiAction::ArchivePasswordPrompt {
                archive,
                inner_paths,
                intent,
                request,
                wrong_prev,
            } => {
                let jobs = Rc::clone(&state.borrow().jobs);
                let is_wanted = || {
                    intent != ArchiveTempIntent::QuickLook
                        || jobs.is_current_archive_preview(request)
                };
                if !is_wanted() {
                    continue;
                }
                let known = state.borrow().password_entered_since(&archive, wrong_prev);
                let pw = known.or_else(|| {
                    let _guard = ModalPromptGuard::enter(state);
                    let palette = state.borrow().theme.palette;
                    let prompt = if wrong_prev {
                        format!(
                            "Incorrect password for \"{}\". Enter password:",
                            archive.display_name()
                        )
                    } else {
                        format!("Enter password for \"{}\":", archive.display_name())
                    };
                    show_text_input_modal(hwnd, &palette, "Archive Password", &prompt, "", true)
                });
                if let Some(password) = pw {
                    let mut inner = state.borrow_mut();
                    let key = archive.to_string_lossy().to_lowercase();
                    inner.archive_passwords.insert(key, password.clone());
                    if !is_wanted() {
                        continue;
                    }
                    if let (Some(ql), [first]) = (&inner.quicklook, inner_paths.as_slice())
                        && intent == ArchiveTempIntent::QuickLook
                    {
                        ql.show_loading(inner_leaf(first));
                    }
                    let tab_id = inner.active_tab().tab_id;
                    inner.jobs.spawn_extract_archive_temp(
                        tab_id,
                        archive,
                        inner_paths,
                        Some(password),
                        intent,
                    );
                }
            }
            DeferredUiAction::ArchiveExtractPasswordPrompt {
                sources,
                destination,
                wrong_prev,
            } => {
                let Some(archive_name) = sources.first().map(|p| p.display_name()) else {
                    continue;
                };
                let known = sources
                    .first()
                    .and_then(|a| state.borrow().password_entered_since(a, wrong_prev));
                let pw = known.or_else(|| {
                    let _guard = ModalPromptGuard::enter(state);
                    let palette = state.borrow().theme.palette;
                    let prompt = if wrong_prev {
                        format!("Incorrect password for \"{archive_name}\". Enter password:")
                    } else {
                        format!("Enter password for \"{archive_name}\":")
                    };
                    show_text_input_modal(hwnd, &palette, "Archive Password", &prompt, "", true)
                });
                if let Some(password) = pw {
                    let mut inner = state.borrow_mut();
                    if let Some(archive) = sources.first() {
                        inner
                            .archive_passwords
                            .insert(archive.to_string_lossy().to_lowercase(), password);
                    }
                    inner.submit_archive_op(
                        WriteVerb::ExtractArchive,
                        sources,
                        destination.clone(),
                        destination,
                    );
                }
            }
            DeferredUiAction::ShowFolderPicker { mode, captured } => {
                let _guard = ModalPromptGuard::enter(state);
                let exclude_this_pc = !matches!(mode, PickerDialogMode::GoTo);
                let (palette, dpi, current_loc, candidates, child_dir_keys) = {
                    let inner = state.borrow();
                    let (cur, cands, child_keys) = inner.build_picker_session_data(exclude_this_pc);
                    (inner.theme.palette, inner.dpi, cur, cands, child_keys)
                };
                let picker_theme = ThemeResources::new(palette, dpi.dpi);
                let loc_table: RefCell<Vec<Location>> = RefCell::new(Vec::new());
                let id_map: RefCell<HashMap<String, usize>> = RefCell::new(HashMap::new());
                let selection = show_folder_picker(hwnd, &picker_theme, &dpi, mode, |query| {
                    let mut ranked = filter_and_rank(&candidates, query, current_loc.as_ref());
                    if exclude_this_pc {
                        ranked.retain(|c| {
                            !matches!(
                                c.location,
                                Location::ThisPc | Location::RecycleBin | Location::Archive { .. }
                            )
                        });
                    }
                    let mut locs = loc_table.borrow_mut();
                    let mut ids = id_map.borrow_mut();
                    ranked
                        .into_iter()
                        .map(|c| {
                            let dedup_key = c.location.edit_string().to_lowercase();
                            let id = if let Some(&existing_id) = ids.get(&dedup_key) {
                                existing_id
                            } else {
                                let next_id = locs.len();
                                locs.push(c.location.clone());
                                ids.insert(dedup_key, next_id);
                                next_id
                            };
                            let badge = picker_badge_for_candidate(&c, &child_dir_keys).to_string();
                            PickerDisplayItem {
                                id,
                                title: c.label,
                                subtitle: String::new(),
                                badge,
                                path_display: c.detail,
                            }
                        })
                        .collect()
                });
                drop(picker_theme);
                drop(_guard);

                if let Some(sel) = selection
                    && let Some(chosen_loc) = loc_table.borrow().get(sel.item_id).cloned()
                {
                    match mode {
                        PickerDialogMode::GoTo => {
                            let mut inner = state.borrow_mut();
                            if sel.open_in_new_tab {
                                inner.open_tab(chosen_loc, true);
                            } else {
                                let existing_idx = inner.tabs.iter().position(|t| {
                                    locations_equal_ci(t.visible_location(), &chosen_loc)
                                });
                                if let Some(idx) = existing_idx {
                                    if idx != inner.active_tab {
                                        inner.switch_to_tab(idx);
                                    } else {
                                        inner.pending_sync.focus_target = Some(inner.listview.hwnd);
                                    }
                                } else {
                                    let active = inner.active_tab;
                                    inner.start_navigation(active, chosen_loc, None, None);
                                }
                            }
                        }
                        PickerDialogMode::MoveTo { .. } | PickerDialogMode::CopyTo { .. } => {
                            let is_move = matches!(mode, PickerDialogMode::MoveTo { .. });
                            let Location::FsPath(dest_dir) = chosen_loc else {
                                state.borrow_mut().deferred_ui =
                                    Some(DeferredUiAction::MessageError {
                                        title: if is_move { "Move" } else { "Copy" }.to_string(),
                                        msg: "Destination must be a filesystem folder.".to_string(),
                                    });
                                continue;
                            };
                            let Some(cap) = captured else {
                                continue;
                            };
                            // The file worker checks that they are still the chosen ones.
                            state.borrow_mut().dispatch_checked_transfer(
                                cap.sources,
                                dest_dir,
                                is_move,
                                None,
                                Some(cap.items),
                            );
                        }
                        PickerDialogMode::CommandPalette => {}
                    }
                }
            }
            DeferredUiAction::OpenWithDialog(path) => {
                let _guard = ModalPromptGuard::enter(state);
                let res = open_with_dialog(&path, hwnd);
                drop(_guard);
                if let Err(msg) = res {
                    state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Open with".to_string(),
                        msg,
                    });
                }
            }
            DeferredUiAction::OpenFileViaShell(path) => {
                // No borrow is held here: ShellExecuteExW can pump messages.
                if let Err(msg) = open_with_default_verb(hwnd, &path) {
                    state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Open".to_string(),
                        msg,
                    });
                }
            }
            DeferredUiAction::OpenTerminalHere(dir) => {
                if let Err(msg) = open_terminal_at(&dir) {
                    state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Open terminal".to_string(),
                        msg,
                    });
                }
            }
            DeferredUiAction::ShowInExplorer { path, select_item } => {
                if let Err(msg) = show_in_file_explorer(&path, select_item) {
                    state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Show in File Explorer".to_string(),
                        msg,
                    });
                }
            }
            DeferredUiAction::ConfigureDefaultExplorer => {
                let _guard = ModalPromptGuard::enter(state);
                let (palette, open_in_tab) = {
                    let inner = state.borrow();
                    (
                        inner.theme.palette,
                        inner.settings.open_external_in_existing_window,
                    )
                };
                let res = show_default_explorer_dialog(hwnd, &palette, open_in_tab);
                drop(_guard);
                let mut inner = state.borrow_mut();
                if res.open_external_in_existing_window
                    != inner.settings.open_external_in_existing_window
                {
                    inner.settings.open_external_in_existing_window =
                        res.open_external_in_existing_window;
                    inner.dirty_settings.default_explorer = true;
                    inner.request_settings_save();
                }
                if let Some(msg) = res.status_notice {
                    inner.status_banner_notice = Some(msg);
                    inner.layout_children();
                    inner.pending_sync.repaint_main = true;
                }
            }
            DeferredUiAction::ConfirmEject(root) => {
                let _guard = ModalPromptGuard::enter(state);
                let (palette, label) = {
                    let inner = state.borrow();
                    let lbl = inner
                        .drives
                        .iter()
                        .find(|drive| same_drive_letter(&root, &drive.root))
                        .map(|drive| drive.list_name())
                        .unwrap_or_else(|| root.display_name());
                    (inner.theme.palette, lbl)
                };
                let prompt = format!("Eject {label}?\n\nClose files on this drive first.");
                let opts = MessageDialogOptions {
                    title: "Eject drive",
                    heading: None,
                    body: &prompt,
                    details: None,
                    icon: MessageIcon::Warning,
                    buttons: MessageButtons::YesNo,
                    default_button: MessageResult::No,
                    copy_text: None,
                };
                let res = show_message_dialog_palette(hwnd, &palette, &opts);
                drop(_guard);
                if res == MessageResult::Yes {
                    let mut inner = state.borrow_mut();
                    let allowed = inner
                        .drives
                        .iter()
                        .any(|drive| same_drive_letter(&root, &drive.root) && eject_allowed(drive));
                    if !allowed {
                        inner.status_banner_notice =
                            Some("That drive can no longer be ejected.".to_string());
                        inner.layout_children();
                        inner.pending_sync.repaint_main = true;
                    } else if !inner.eject_busy {
                        if inner
                            .watched_dir
                            .as_ref()
                            .is_some_and(|w| same_drive_letter(w, &root))
                        {
                            inner.watcher.take();
                            inner.watched_dir = None;
                        }
                        inner.eject_busy = true;
                        inner.jobs.spawn_eject(root);
                    }
                }
            }
            DeferredUiAction::ConfirmDeleteFromRecycle { sources } => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let desc = if sources.len() == 1 {
                    "this item".to_string()
                } else {
                    format!("these {} items", sources.len())
                };
                let prompt = format!(
                    "Are you sure you want to permanently delete {desc} from the Recycle Bin?\n\nThis cannot be undone."
                );
                let opts = build_delete_confirm_options("Delete from Recycle Bin", &prompt);
                let res = show_message_dialog_palette(hwnd, &palette, &opts);
                drop(_guard);
                if res == MessageResult::Yes {
                    let mut inner = state.borrow_mut();
                    let hwnd_main = inner.hwnd;
                    let ops = inner.ensure_ops_sta();
                    match ops.submit(
                        WriteVerb::DeleteFromRecycle,
                        sources,
                        None,
                        false,
                        hwnd_main,
                    ) {
                        Ok(_) => {
                            inner.refresh_chrome_only();
                            unsafe {
                                SetTimer(Some(hwnd_main), IDT_TRANSFER_SHOW, 180, None);
                            }
                        }
                        Err(e) => {
                            inner.deferred_ui = Some(DeferredUiAction::MessageError {
                                title: "Delete from Recycle Bin".to_string(),
                                msg: e.message(),
                            });
                        }
                    }
                }
            }
            DeferredUiAction::ConfirmEmptyRecycleBin { summary } => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let prompt = match summary {
                    Some((item_count, total_bytes)) => {
                        let noun = if item_count == 1 { "item" } else { "items" };
                        format!(
                            "Are you sure you want to permanently delete {item_count} {noun} ({}) from the Recycle Bin?\n\nThis cannot be undone.",
                            format_total_size_human(total_bytes)
                        )
                    }
                    None => "Are you sure you want to permanently empty the Recycle Bin?\n\nThis cannot be undone.".to_string(),
                };
                let opts = build_delete_confirm_options("Empty Recycle Bin", &prompt);
                let res = show_message_dialog_palette(hwnd, &palette, &opts);
                drop(_guard);
                if res == MessageResult::Yes {
                    let mut inner = state.borrow_mut();
                    let hwnd_main = inner.hwnd;
                    let ops = inner.ensure_ops_sta();
                    match ops.submit(
                        WriteVerb::EmptyRecycleBin,
                        Vec::new(),
                        None,
                        false,
                        hwnd_main,
                    ) {
                        Ok(_) => {
                            inner.refresh_chrome_only();
                            unsafe {
                                SetTimer(Some(hwnd_main), IDT_TRANSFER_SHOW, 180, None);
                            }
                        }
                        Err(e) => {
                            inner.deferred_ui = Some(DeferredUiAction::MessageError {
                                title: "Empty Recycle Bin".to_string(),
                                msg: e.message(),
                            });
                        }
                    }
                }
            }
            DeferredUiAction::OpenRecycleBinInExplorer => {
                if let Err(msg) = open_recycle_bin_in_explorer() {
                    state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Open in File Explorer".to_string(),
                        msg,
                    });
                }
            }
            DeferredUiAction::PickExtractFolder {
                archive,
                inner_filter,
            } => {
                let _guard = ModalPromptGuard::enter(state);
                let dest = pick_folder_dialog(hwnd, "Choose Destination Folder for Extraction");
                drop(_guard);
                if let Some(dest_dir) = dest {
                    let mut sources = Vec::with_capacity(1 + inner_filter.len());
                    sources.push(archive);
                    for rel in inner_filter {
                        sources.push(WidePath::from_str_lossless(&rel));
                    }
                    state.borrow_mut().submit_archive_op(
                        WriteVerb::ExtractArchive,
                        sources,
                        dest_dir.clone(),
                        dest_dir,
                    );
                }
            }
            DeferredUiAction::ShowRecentOpDetail {
                summary,
                detail,
                reveal_target,
            } => {
                let pal = state.borrow().theme.palette;
                let has_reveal = reveal_target.is_some();
                let body = if has_reveal {
                    format!("{detail}\n\nReveal completed items in the destination folder?")
                } else {
                    detail.clone()
                };
                let _guard = ModalPromptGuard::enter(state);
                let res = show_message_dialog_palette(
                    hwnd,
                    &pal,
                    &MessageDialogOptions {
                        title: "Recent Operation",
                        heading: Some(&summary),
                        body: &body,
                        details: None,
                        icon: MessageIcon::Info,
                        buttons: if has_reveal {
                            MessageButtons::YesNo
                        } else {
                            MessageButtons::Ok
                        },
                        default_button: if has_reveal {
                            MessageResult::Yes
                        } else {
                            MessageResult::Ok
                        },
                        copy_text: Some(&detail),
                    },
                );
                drop(_guard);
                if res == MessageResult::Yes
                    && let Some((dest_dir, keys)) = reveal_target
                {
                    state.borrow_mut().reveal_transfer_targets(dest_dir, keys);
                }
            }
            DeferredUiAction::OpenCommandPalette => {
                let (entries, palette, dpi) = {
                    let s = state.borrow();
                    let in_flight = s.in_flight_ops();
                    let elig = CommandEligibility::compute_with_in_flight(
                        s.active_tab(),
                        has_clipboard_files(),
                        &in_flight,
                    );
                    let can_ql = s.focused_row_target().is_some()
                        || matches!(s.active_tab().visible_location(), Location::Archive { .. });
                    let is_fs = s.active_tab().visible_location().as_fs_path().is_some();
                    let entries = build_command_reference(
                        &elig,
                        can_ql,
                        s.undo_stack.can_undo(),
                        s.undo_stack.can_redo(),
                        is_fs,
                    );
                    (entries, s.theme.palette, s.dpi)
                };
                let picker_theme = ThemeResources::new(palette, dpi.dpi);
                let entries_for_query = entries.clone();
                let _guard = ModalPromptGuard::enter(state);
                let sel = show_folder_picker(
                    hwnd,
                    &picker_theme,
                    &dpi,
                    PickerDialogMode::CommandPalette,
                    move |query| {
                        filter_command_reference(&entries_for_query, query)
                            .into_iter()
                            .map(|(idx, entry)| {
                                let status = if entry.enabled {
                                    entry.category.to_string()
                                } else {
                                    format!("{} · Unavailable here", entry.category)
                                };
                                PickerDisplayItem {
                                    id: idx,
                                    title: entry.title.to_string(),
                                    subtitle: status,
                                    badge: entry.shortcut.to_string(),
                                    path_display: String::new(),
                                }
                            })
                            .collect()
                    },
                );
                drop(_guard);
                if let Some(choice) = sel
                    && let Some(entry) = entries.get(choice.item_id)
                {
                    if entry.enabled {
                        state.borrow_mut().execute_command(entry.command);
                    } else {
                        let mut s = state.borrow_mut();
                        s.status_banner_notice = Some(format!(
                            "\"{}\" is not available in the current view.",
                            entry.title
                        ));
                        s.refresh_chrome_only();
                    }
                }
            }
        }
        flush_win_sync(state);
    }
    if ran_any {
        restore_focus_if_main_focused(state);
    }
}

/// Hand changed settings to the background saver. Never waits for the disk.
fn submit_settings(inner: &mut WindowInner, now: bool) {
    if let Some(ref saver) = inner.settings_saver
        && inner.dirty_settings.any()
    {
        let dirty = std::mem::take(&mut inner.dirty_settings);
        saver.submit(inner.settings.clone(), dirty, now);
    }
}

/// Hand the window's placement, and its tabs if they are to be reopened, to the background saver.
fn save_session(inner: &mut WindowInner) {
    inner.capture_window_placement();
    if inner.settings.reopen_previous_tabs {
        inner.settings.last_session_tabs = inner.tab_strings();
        inner.dirty_settings.session_tabs = true;
    }
    inner.settings_save_posted = false;
    submit_settings(inner, true);
}

/// Wait, for a limited time, until all settings are on disk. Only for the ways out of the app.
fn flush_settings_outside(state: &Rc<RefCell<WindowInner>>, timeout: Duration) {
    let saver = {
        let mut inner = state.borrow_mut();
        submit_settings(&mut inner, true);
        inner.settings_saver.clone()
    };
    if let Some(saver) = saver {
        let _ = saver.flush(timeout);
    }
}

unsafe extern "system" fn main_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let res = catch_unwind(AssertUnwindSafe(|| unsafe {
        wnd_proc_inner(hwnd, msg, wparam, lparam)
    }));
    res.unwrap_or_else(|_| {
        crate::crash::note_abandoned_message(msg);
        LRESULT(0)
    })
}

unsafe fn wnd_proc_inner(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_CREATE {
        let _ = lparam.0 as *const CREATESTRUCTW;
        return LRESULT(0);
    }

    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowInner>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { Rc::from_raw(ptr) };
    let state_keep = Rc::clone(&state);
    std::mem::forget(state_keep);

    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_SIZE => {
            state.borrow_mut().layout_children();
            flush_win_sync(&state);
            if wparam.0 == SIZE_RESTORED as usize || wparam.0 == SIZE_MAXIMIZED as usize {
                state.borrow_mut().capture_window_placement();
            }
            return LRESULT(0);
        }
        WM_EXITSIZEMOVE => {
            state.borrow_mut().capture_window_placement();
            return LRESULT(0);
        }
        WM_PAINT => {
            if let Ok(inner) = state.try_borrow() {
                inner.paint_chrome();
            } else {
                let mut ps = PAINTSTRUCT::default();
                unsafe {
                    let _ = BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                }
            }
            return LRESULT(0);
        }
        WM_COPYDATA => {
            if lparam.0 == 0 {
                return LRESULT(0);
            }
            let cds = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
            if let Some(path) = decode_unpin_copydata(cds) {
                {
                    let Ok(mut inner) = state.try_borrow_mut() else {
                        return LRESULT(0);
                    };
                    inner.apply_jump_list_removals(&[path]);
                    inner.schedule_jump_list(true);
                }
                flush_win_sync(&state);
                return LRESULT(1);
            }
            let Some((opt_loc, select_key)) = decode_external_open_copydata(cds) else {
                return LRESULT(0);
            };
            {
                let Ok(mut inner) = state.try_borrow_mut() else {
                    return LRESULT(0);
                };
                if inner.in_modal_prompt {
                    return LRESULT(0);
                }
                let loc = resolve_startup_location(opt_loc);
                inner.open_tab_with_reveal(loc, select_key, true);
            }
            flush_win_sync(&state);
            unsafe {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
            }
            return LRESULT(1);
        }
        WM_ACTIVATE => {
            let active = (wparam.0 & 0xFFFF) != 0;
            let mut updated = false;
            if let Ok(mut inner) = state.try_borrow_mut() {
                inner.window_active = active;
                if !active {
                    inner.remember_current_focus_child();
                    inner.cancel_pending_click_rename();
                }
                inner.this_pc_view.set_window_active(active);
                inner.sync_drive_space_refresh_timer();
                inner.pending_sync.repaint_lv = true;
                inner.pending_sync.repaint_main = true;
                if active {
                    inner.schedule_jump_list(false);
                    if matches!(inner.active_tab().visible_location(), Location::ThisPc) {
                        inner.maybe_refresh_drives(false);
                    }
                }
                updated = true;
            }
            if updated {
                flush_win_sync(&state);
            }
        }
        WM_SETFOCUS => {
            let target = state
                .try_borrow()
                .ok()
                .and_then(|inner| inner.compute_restore_focus_target());
            if let Some(target_hwnd) = target {
                unsafe {
                    let _ = SetFocus(Some(target_hwnd));
                    let _ = InvalidateRect(Some(target_hwnd), None, false);
                }
                return LRESULT(0);
            }
        }
        WM_KILLFOCUS => {
            let next_focus = HWND(wparam.0 as *mut _);
            if !next_focus.0.is_null()
                && unsafe { IsChild(hwnd, next_focus).as_bool() }
                && let Ok(mut inner) = state.try_borrow_mut()
            {
                inner.focused_chrome_idx = None;
                inner.last_focused_child = Some(next_focus);
            }
        }
        WM_SETCURSOR => {
            let mut pt = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
                let _ = ScreenToClient(hwnd, &mut pt);
            }
            let Ok(inner) = state.try_borrow() else {
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            };
            let sr = inner.splitter_rect;
            drop(inner);
            if pt.x >= sr.left && pt.x < sr.right && pt.y >= sr.top && pt.y < sr.bottom {
                unsafe {
                    if let Ok(cur) = LoadCursorW(None, IDC_SIZEWE) {
                        SetCursor(Some(cur));
                    }
                }
                return LRESULT(1);
            }
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut need_flush = false;
            {
                let mut inner = state.borrow_mut();
                if inner.dragging_splitter {
                    let new_dip = inner.dpi.dip_width(x).clamp(150, 460);
                    if inner.settings.nav_pane_width_dip != new_dip {
                        inner.settings.nav_pane_width_dip = new_dip;
                        inner.dirty_settings.nav_pane_width_dip = true;
                        inner.layout_children();
                        inner.pending_sync.repaint_main = true;
                        need_flush = true;
                    }
                } else if let Some(mut drag) = inner.pin_drag {
                    let mut pt = POINT { x, y };
                    unsafe {
                        let _ = ClientToScreen(hwnd, &mut pt);
                        let _ = ScreenToClient(inner.treeview.hwnd, &mut pt);
                    }
                    if let Some((slot, anchor_hitem, after)) =
                        inner.treeview.pin_reorder_slot_at_client_y(pt.y)
                    {
                        drag.drop_slot = slot;
                        inner.pin_drag = Some(drag);
                        inner.treeview.set_insert_mark(
                            anchor_hitem,
                            after,
                            inner.theme.palette.focus,
                        );
                    }
                } else if let Some(mut drag) = inner.tab_drag {
                    let threshold = inner.dpi.scale(6);
                    if !drag.dragging && (x - drag.start_x).abs() >= threshold {
                        drag.dragging = true;
                    }
                    if drag.dragging
                        && let Some(drop_idx) = inner.chrome.tab_drop_index(x)
                    {
                        drag.drop_idx = drop_idx;
                        let ind_x = inner.chrome.tab_drop_indicator_x(drop_idx);
                        inner.chrome.set_drag_indicator(ind_x);
                        inner.pending_sync.repaint_main = true;
                        need_flush = true;
                    }
                    inner.tab_drag = Some(drag);
                } else {
                    let new_hover = inner.chrome.hit_test(x, y);
                    if new_hover != inner.hover_target {
                        inner.set_hover_target(new_hover);
                        need_flush = true;
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        unsafe {
                            let _ = TrackMouseEvent(&mut tme);
                        }
                    }
                }
            }
            if need_flush {
                flush_win_sync(&state);
            }
            return LRESULT(0);
        }
        WM_MOUSELEAVE_MSG => {
            let mut need_flush = false;
            {
                let mut inner = state.borrow_mut();
                if inner.hover_target.is_some() {
                    inner.set_hover_target(None);
                    need_flush = true;
                }
            }
            if need_flush {
                flush_win_sync(&state);
            }
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut capture = false;
            let mut handled = false;
            {
                let mut inner = state.borrow_mut();
                let sr = inner.splitter_rect;
                if x >= sr.left && x < sr.right && y >= sr.top && y < sr.bottom {
                    inner.dragging_splitter = true;
                    capture = true;
                    handled = true;
                } else if let Some((sep_rc, sep_loc)) =
                    inner.chrome.hit_test_breadcrumb_separator(x, y)
                {
                    handled = true;
                    if inner.address_editing {
                        inner.set_address_editing(false);
                    }
                    inner.prepare_breadcrumb_children_menu(sep_loc, sep_rc);
                } else if let Some(target) = inner.chrome.hit_test(x, y) {
                    handled = true;
                    match target {
                        ChromeTarget::Tab(idx) => {
                            if inner.address_editing {
                                inner.set_address_editing(false);
                            }
                            inner.tab_drag = Some(TabDragState {
                                source_idx: idx,
                                start_x: x,
                                dragging: false,
                                drop_idx: idx,
                            });
                            capture = true;
                        }
                        ChromeTarget::BreadcrumbSegment(_) | ChromeTarget::BreadcrumbEmptySpace => {
                            if inner.address_editing && target != ChromeTarget::BreadcrumbEmptySpace
                            {
                                inner.set_address_editing(false);
                            }
                            inner.activate_chrome_target(&target);
                        }
                        _ => {
                            if inner.address_editing {
                                inner.set_address_editing(false);
                            }
                            let is_enabled = inner
                                .chrome
                                .buttons
                                .iter()
                                .find(|b| b.target == target)
                                .is_none_or(|b| b.enabled);
                            if is_enabled {
                                inner.pressed_target = Some(target);
                                capture = true;
                            }
                            inner.pending_sync.repaint_main = true;
                        }
                    }
                } else if inner.address_editing {
                    inner.set_address_editing(false);
                }
            }
            if capture {
                unsafe {
                    SetCapture(hwnd);
                }
            }
            drain_deferred_ui(&state);
            if handled {
                return LRESULT(0);
            }
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut release = false;
            {
                let mut inner = state.borrow_mut();
                if inner.dragging_splitter {
                    inner.dragging_splitter = false;
                    inner.request_settings_save();
                    release = true;
                } else if let Some(drag) = inner.pin_drag.take() {
                    release = true;
                    inner.treeview.clear_insert_mark();
                    if let Some(insert_idx) = compute_pin_reorder(
                        inner.settings.pins.len(),
                        drag.source_idx,
                        drag.drop_slot,
                    ) {
                        let moved = inner.settings.pins.remove(drag.source_idx);
                        inner.settings.pins.insert(insert_idx, moved);
                        inner.persist_pins();
                    }
                } else if let Some(drag) = inner.tab_drag.take() {
                    release = true;
                    inner.chrome.set_drag_indicator(None);
                    inner.pending_sync.repaint_main = true;
                    if drag.dragging {
                        if let Some((insert_idx, new_active)) = compute_tab_reorder(
                            inner.tabs.len(),
                            inner.active_tab,
                            drag.source_idx,
                            drag.drop_idx,
                        ) {
                            let moved = inner.tabs.remove(drag.source_idx);
                            inner.tabs.insert(insert_idx, moved);
                            inner.active_tab = new_active;
                            inner.refresh_chrome_only();
                        }
                    } else if inner.chrome.hit_test(x, y)
                        == Some(ChromeTarget::Tab(drag.source_idx))
                    {
                        inner.switch_to_tab(drag.source_idx);
                    }
                } else if let Some(pressed) = inner.pressed_target.take() {
                    release = true;
                    inner.pending_sync.repaint_main = true;
                    if inner.chrome.hit_test(x, y).as_ref() == Some(&pressed) {
                        let is_enabled = inner
                            .chrome
                            .buttons
                            .iter()
                            .find(|b| b.target == pressed)
                            .is_none_or(|b| b.enabled);
                        if is_enabled {
                            inner.activate_chrome_target(&pressed);
                        }
                    }
                }
            }
            if release {
                unsafe {
                    let _ = ReleaseCapture();
                }
                drain_deferred_ui(&state);
                return LRESULT(0);
            }
        }
        WM_RBUTTONDOWN => {
            let mut release = false;
            {
                let mut inner = state.borrow_mut();
                if inner.pin_drag.take().is_some() {
                    inner.treeview.clear_insert_mark();
                    release = true;
                }
            }
            if release {
                unsafe {
                    let _ = ReleaseCapture();
                }
                return LRESULT(0);
            }
        }
        WM_CAPTURECHANGED => {
            let mut need_flush = false;
            {
                let mut inner = state.borrow_mut();
                inner.dragging_splitter = false;
                if inner.pin_drag.take().is_some() {
                    inner.treeview.clear_insert_mark();
                }
                if let Some(drag) = inner.tab_drag.take() {
                    if drag.dragging {
                        inner.chrome.set_drag_indicator(None);
                    }
                    inner.pending_sync.repaint_main = true;
                    need_flush = true;
                }
                if inner.pressed_target.take().is_some() {
                    inner.pending_sync.repaint_main = true;
                    need_flush = true;
                }
            }
            if need_flush {
                flush_win_sync(&state);
            }
        }
        WM_MBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut handled = false;
            {
                let mut inner = state.borrow_mut();
                match inner.chrome.hit_test(x, y) {
                    Some(ChromeTarget::Tab(idx)) => {
                        inner.close_tab(idx);
                        handled = true;
                    }
                    Some(ChromeTarget::BreadcrumbSegment(loc)) => {
                        inner.open_tab(loc, false);
                        handled = true;
                    }
                    _ => {}
                }
            }
            if handled {
                drain_deferred_ui(&state);
                return LRESULT(0);
            }
        }
        WM_XBUTTONUP => {
            let xb = ((wparam.0 >> 16) & 0xFFFF) as u16;
            if let Some(cmd) = command_for_xbutton(xb) {
                state.borrow_mut().execute_command(cmd);
                drain_deferred_ui(&state);
                return LRESULT(1);
            }
        }
        WM_APPCOMMAND_MSG => {
            let app_cmd = ((lparam.0 >> 16) & 0x0FFF) as usize;
            let cmd = match app_cmd {
                APPCOMMAND_BROWSER_BACKWARD => Some(Command::Back),
                APPCOMMAND_BROWSER_FORWARD => Some(Command::Forward),
                _ => None,
            };
            if let Some(c) = cmd {
                state.borrow_mut().execute_command(c);
                drain_deferred_ui(&state);
                return LRESULT(1);
            }
        }
        WM_CONTEXTMENU => {
            state.borrow_mut().cancel_pending_click_rename();
            let target_hwnd = HWND(wparam.0 as *mut _);
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let is_keyboard = x == -1 && y == -1;
            let pt = if is_keyboard {
                let mut cp = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut cp);
                }
                cp
            } else {
                POINT { x, y }
            };
            let (
                lv,
                this_pc_hwnd,
                tv,
                hdr_hwnd,
                list_rect,
                overlay_p,
                overlay_s,
                is_details_mode,
                this_pc_vis,
            ) = {
                let inner = state.borrow();
                (
                    inner.listview.hwnd,
                    inner.this_pc_view.hwnd,
                    inner.treeview.hwnd,
                    inner.listview.header_hwnd(),
                    inner.list_rect,
                    inner.btn_overlay_primary,
                    inner.btn_overlay_secondary,
                    inner.settings.view_mode == FolderViewMode::Detailed,
                    inner.this_pc_intended_visible,
                )
            };
            let hit_header = !is_keyboard
                && is_details_mode
                && !this_pc_vis
                && hdr_hwnd.is_some_and(|h| {
                    if target_hwnd == h {
                        return true;
                    }
                    let mut rc = RECT::default();
                    unsafe { GetWindowRect(h, &mut rc) }.is_ok()
                        && pt.x >= rc.left
                        && pt.x < rc.right
                        && pt.y >= rc.top
                        && pt.y < rc.bottom
                });
            if hit_header {
                state.borrow_mut().prepare_header_context_menu(pt);
                drain_deferred_ui(&state);
                return LRESULT(0);
            }
            if target_hwnd == tv {
                if is_keyboard
                    && let Some((hitem, rc)) = state.borrow().treeview.focused_item_screen_rect()
                {
                    let kb_pt = POINT {
                        x: (rc.left + rc.right) / 2,
                        y: rc.bottom,
                    };
                    state
                        .borrow_mut()
                        .prepare_tree_context_menu_for_hitem(hitem.0, kb_pt);
                } else {
                    state.borrow_mut().prepare_tree_context_menu(pt);
                }
                drain_deferred_ui(&state);
                return LRESULT(0);
            } else if target_hwnd == lv
                || target_hwnd == this_pc_hwnd
                || target_hwnd == overlay_p
                || target_hwnd == overlay_s
                || target_hwnd == hwnd
            {
                let mut client_pt = pt;
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut client_pt);
                }
                if target_hwnd == hwnd && !is_keyboard {
                    let tab_hit = state.borrow().chrome.hit_test_tab(client_pt.x, client_pt.y);
                    if let Some(tab_idx) = tab_hit {
                        state.borrow_mut().prepare_tab_context_menu(tab_idx, pt);
                        drain_deferred_ui(&state);
                        return LRESULT(0);
                    }
                    let bread_hit = state
                        .borrow()
                        .chrome
                        .hit_test_breadcrumb(client_pt.x, client_pt.y);
                    if let Some((_, bread_loc)) = bread_hit {
                        state
                            .borrow_mut()
                            .prepare_breadcrumb_context_menu(bread_loc, pt);
                        drain_deferred_ui(&state);
                        return LRESULT(0);
                    }
                }
                let in_list = target_hwnd == lv
                    || target_hwnd == this_pc_hwnd
                    || target_hwnd == overlay_p
                    || target_hwnd == overlay_s
                    || (is_keyboard && unsafe { GetFocus() } == lv)
                    || (is_keyboard && unsafe { GetFocus() } == this_pc_hwnd)
                    || (client_pt.x >= list_rect.left
                        && client_pt.x < list_rect.right
                        && client_pt.y >= list_rect.top
                        && client_pt.y < list_rect.bottom);
                if in_list {
                    if !is_keyboard && state.borrow().list_view_intended_visible {
                        state.borrow_mut().sync_list_selection_for_context_click(pt);
                        flush_win_sync(&state);
                    }
                    state.borrow_mut().prepare_list_context_menu(pt);
                    drain_deferred_ui(&state);
                    return LRESULT(0);
                }
            }
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            let suggested = unsafe { &*(lparam.0 as *const RECT) };
            {
                let mut inner = state.borrow_mut();
                let compact = inner.settings.compact_rows;
                let palette = match inner.theme_override {
                    Some(ThemeKind::Dark) => Palette::dark(),
                    Some(ThemeKind::Light) => Palette::light(),
                    Some(ThemeKind::HighContrast) => Palette::high_contrast(),
                    None => Palette::detect(),
                };
                inner.dpi = DpiMetrics::from_dpi(new_dpi, compact, false);
                inner.theme = ThemeResources::new(palette, new_dpi);
                inner.companion_icons.clear();
                let row_h = inner.dpi.row_h;
                inner.listview.rebuild_image_list(row_h, new_dpi);
                inner.treeview.rebuild_image_list(new_dpi);
                inner.request_missing_tree_icons();
                let WindowInner {
                    ref listview,
                    ref this_pc_view,
                    ref treeview,
                    ref theme,
                    edit_address,
                    edit_filter,
                    edit_inline,
                    btn_overlay_primary,
                    btn_overlay_secondary,
                    ..
                } = *inner;
                listview.apply_theme(theme);
                this_pc_view.apply_theme(theme.palette, new_dpi);
                treeview.apply_theme(theme, row_h);
                let use_dark = theme.palette.kind == ThemeKind::Dark;
                let is_hc = theme.palette.kind == ThemeKind::HighContrast;
                for h in [
                    edit_address,
                    edit_filter,
                    edit_inline,
                    btn_overlay_primary,
                    btn_overlay_secondary,
                ] {
                    if !is_hc {
                        apply_control_theme(h, use_dark);
                    }
                }
                for h in [
                    edit_address,
                    edit_filter,
                    btn_overlay_primary,
                    btn_overlay_secondary,
                ] {
                    unsafe {
                        SendMessageW(
                            h,
                            WM_SETFONT_MSG,
                            Some(WPARAM(theme.font_body.0 as usize)),
                            Some(LPARAM(0)),
                        );
                    }
                }
                configure_inline_edit_metrics(edit_inline, theme.font_body);
            }
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            state.borrow_mut().layout_children();
            flush_win_sync(&state);
            return LRESULT(0);
        }
        WM_THEMECHANGED | WM_SYSCOLORCHANGE | WM_SETTINGCHANGE => {
            {
                let mut inner = state.borrow_mut();
                let palette = match inner.theme_override {
                    Some(ThemeKind::Dark) => Palette::dark(),
                    Some(ThemeKind::Light) => Palette::light(),
                    Some(ThemeKind::HighContrast) => Palette::high_contrast(),
                    None => Palette::detect(),
                };
                apply_immersive_dark_titlebar(hwnd, &palette);
                inner.theme = ThemeResources::new(palette, inner.dpi.dpi);
                let row_h = inner.dpi.row_h;
                let cur_dpi = inner.dpi.dpi;
                let WindowInner {
                    ref listview,
                    ref this_pc_view,
                    ref treeview,
                    ref theme,
                    edit_address,
                    edit_filter,
                    edit_inline,
                    btn_overlay_primary,
                    btn_overlay_secondary,
                    ..
                } = *inner;
                listview.apply_theme(theme);
                this_pc_view.apply_theme(theme.palette, cur_dpi);
                treeview.apply_theme(theme, row_h);
                let use_dark = theme.palette.kind == ThemeKind::Dark;
                let is_hc = theme.palette.kind == ThemeKind::HighContrast;
                for h in [
                    edit_address,
                    edit_filter,
                    edit_inline,
                    btn_overlay_primary,
                    btn_overlay_secondary,
                ] {
                    if !is_hc {
                        apply_control_theme(h, use_dark);
                    }
                }
                for h in [
                    edit_address,
                    edit_filter,
                    btn_overlay_primary,
                    btn_overlay_secondary,
                ] {
                    unsafe {
                        SendMessageW(
                            h,
                            WM_SETFONT_MSG,
                            Some(WPARAM(theme.font_body.0 as usize)),
                            Some(LPARAM(0)),
                        );
                    }
                }
                configure_inline_edit_metrics(edit_inline, theme.font_body);
                if let Some(ref ql) = inner.quicklook {
                    ql.update_theme(palette);
                }
                inner.pending_sync.repaint_main = true;
                inner.pending_sync.repaint_lv = true;
                inner.pending_sync.repaint_tv = true;
            }
            flush_win_sync(&state);
        }
        WM_CTLCOLOREDIT => {
            if let Ok(inner) = state.try_borrow() {
                let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut _);
                unsafe {
                    SetTextColor(hdc, inner.theme.palette.text);
                    windows::Win32::Graphics::Gdi::SetBkColor(hdc, inner.theme.palette.input_bg);
                }
                return LRESULT(inner.theme.brush_input.0 as isize);
            }
        }
        WM_APP_WAKE => {
            let jobs = Rc::clone(&state.borrow().jobs);
            jobs.take_wake();
            let start = qpc_now();
            let mut more = false;
            let mut dirty_paths: Vec<WidePath> = Vec::new();
            let mut unavail_paths: Vec<WidePath> = Vec::new();
            while let Some(ev) = jobs.try_recv() {
                match ev {
                    JobEvent::WatcherDirty { path } => {
                        push_unique_wide_path_ci(&mut dirty_paths, path);
                    }
                    JobEvent::WatcherUnavailable { path } => {
                        push_unique_wide_path_ci(&mut unavail_paths, path);
                    }
                    other => {
                        state.borrow_mut().handle_job_event(other);
                    }
                }
                if crate::metrics::ticks_to_us(qpc_now().saturating_sub(start)) >= 4_000 {
                    more = true;
                    break;
                }
            }
            for path in jobs.drain_watcher_dirty() {
                push_unique_wide_path_ci(&mut dirty_paths, path);
            }
            for path in jobs.drain_watcher_unavailable() {
                push_unique_wide_path_ci(&mut unavail_paths, path);
            }
            while let Some(probe) = jobs.pop_address_probe() {
                state.borrow_mut().handle_address_probe_result(probe);
            }
            for path in &dirty_paths {
                state.borrow_mut().handle_watcher_dirty(path);
            }
            for path in &unavail_paths {
                state.borrow_mut().handle_watcher_unavailable(path);
            }
            if more {
                jobs.schedule_more_drain();
            }
            drain_deferred_ui(&state);
            return LRESULT(0);
        }
        windows::Win32::UI::WindowsAndMessaging::WM_TIMER => {
            let id = wparam.0;
            if id == IDT_PENDING_OVERLAY {
                unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_PENDING_OVERLAY);
                }
                {
                    let mut inner = state.borrow_mut();
                    if let Some(ref mut refresh) = inner.refresh {
                        refresh.show_status = refresh.by_user;
                    }
                    let focus_btn = if let Some(ref mut pend) = inner.active_tab_mut().pending {
                        pend.show_overlay = true;
                        pend.focus_was_in_list
                    } else {
                        false
                    };
                    inner.refresh_chrome_and_overlays();
                    if focus_btn {
                        inner.pending_sync.focus_target = Some(inner.btn_overlay_primary);
                    }
                }
                flush_win_sync(&state);
                return LRESULT(0);
            } else if id == IDT_FILTER_DEBOUNCE {
                unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_FILTER_DEBOUNCE);
                }
                let text = get_window_text_string(state.borrow().edit_filter);
                state.borrow_mut().apply_filter_text(text);
                flush_win_sync(&state);
                return LRESULT(0);
            } else if id == IDT_REFRESH_DUE {
                unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_REFRESH_DUE);
                }
                {
                    let mut inner = state.borrow_mut();
                    // A navigation in progress replaces the list, or refreshes it if cancelled.
                    if inner.active_tab().last_dirty && inner.active_tab().pending.is_none() {
                        inner.active_folder_changed(false);
                    }
                }
                flush_win_sync(&state);
                return LRESULT(0);
            } else if id == IDT_BENCH_STEP {
                state.borrow_mut().run_next_bench_action();
                drain_deferred_ui(&state);
                return LRESULT(0);
            } else if id == IDT_BENCH_EXIT {
                unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_BENCH_EXIT);
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                return LRESULT(0);
            } else if id == IDT_DEFER_INIT {
                unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_DEFER_INIT);
                    let _ = PostMessageW(Some(hwnd), WM_APP_DEFER_INIT, WPARAM(0), LPARAM(0));
                }
                return LRESULT(0);
            } else if id == IDT_TRANSFER_SHOW {
                unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_TRANSFER_SHOW);
                }
                let maybe_launch = {
                    let inner = state.borrow();
                    if inner.transfer_win.is_none()
                        && inner.ops_is_busy()
                        && let Some(ref ops) = inner.ops_sta
                        && let Some(ctrl) = ops.active_transfer()
                    {
                        Some((ctrl, inner.theme.palette, ops.queued_count()))
                    } else {
                        None
                    }
                };
                if let Some((ctrl, palette, queued)) = maybe_launch
                    && let Some(tw) =
                        TransferProgressWindow::create_with_queued(hwnd, ctrl, palette, queued)
                {
                    state.borrow_mut().transfer_win = Some(tw);
                }
                return LRESULT(0);
            } else if id == IDT_CLICK_RENAME {
                unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_CLICK_RENAME);
                }
                let should_begin = {
                    let mut inner = state.borrow_mut();
                    let Some(pending) = inner.pending_click_rename.take() else {
                        return LRESULT(0);
                    };
                    let focus_ok = unsafe { GetFocus() } == inner.listview.hwnd;
                    let sole_ok = inner.active_tab().committed.as_ref().is_some_and(|view| {
                        matches!(view.location, Location::FsPath(_))
                            && view.selected_keys.len() == 1
                            && view.selected_keys.contains(&pending.key)
                    });
                    if pending.armed
                        && inner.window_active
                        && inner.inline_mode.is_none()
                        && !inner.in_modal_prompt
                        && focus_ok
                        && sole_ok
                    {
                        inner.begin_inline_rename();
                        true
                    } else {
                        false
                    }
                };
                if should_begin {
                    drain_deferred_ui(&state);
                    flush_win_sync(&state);
                }
                return LRESULT(0);
            } else if id == IDT_DRIVE_SPACE_REFRESH {
                if let Ok(mut inner) = state.try_borrow_mut() {
                    if inner.window_active && inner.this_pc_intended_visible {
                        inner.maybe_refresh_drives(false);
                    } else {
                        inner.sync_drive_space_refresh_timer();
                    }
                }
                return LRESULT(0);
            } else if id == IDT_DRAG_TAB_HOVER {
                unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_DRAG_TAB_HOVER);
                }
                let switched = if let Ok(mut inner) = state.try_borrow_mut() {
                    if let Some(target_tab_id) = inner.drag_hover_tab_id.take()
                        && let Some(target_idx) =
                            inner.tabs.iter().position(|t| t.tab_id == target_tab_id)
                        && target_idx != inner.active_tab
                    {
                        inner.switch_to_tab(target_idx);
                        // Keep focus unchanged during active OLE drag-and-drop.
                        inner.pending_sync.focus_target = None;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if switched {
                    flush_win_sync(&state);
                }
                return LRESULT(0);
            }
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if code == BN_CLICKED {
                match id {
                    IDC_BTN_OVERLAY_PRIMARY => {
                        let inner = state.borrow();
                        let tab = inner.active_tab();
                        let cmd = if tab.pending.is_some() {
                            Some(Command::CancelPending)
                        } else if tab.error.is_some() {
                            Some(Command::Back)
                        } else if tab.search_in_progress
                            || tab.search_error.is_some()
                            || !tab.saved_filter.is_empty()
                        {
                            Some(Command::ClearFilter)
                        } else {
                            None
                        };
                        drop(inner);
                        if let Some(c) = cmd {
                            state.borrow_mut().execute_command(c);
                        }
                    }
                    IDC_BTN_OVERLAY_SECONDARY => {
                        let is_err = state.borrow().active_tab().error.is_some();
                        if is_err {
                            state.borrow_mut().execute_command(Command::RetryNav);
                        } else {
                            state
                                .borrow_mut()
                                .execute_command(Command::ToggleSearchSubfolders);
                        }
                    }
                    _ => {}
                }
                drain_deferred_ui(&state);
                return LRESULT(0);
            } else if id == IDC_EDIT_FILTER && code == EN_CHANGE {
                let (suppressed, debounce_ms) = {
                    // Typing never arrives while the state is borrowed. That is only our own
                    // change of the text, which must not start a filter run.
                    let Ok(s) = state.try_borrow() else {
                        return LRESULT(0);
                    };
                    let ms = if s.active_tab().search_subfolders {
                        120
                    } else {
                        40
                    };
                    (s.suppress_edit_change, ms)
                };
                if !suppressed {
                    unsafe {
                        SetTimer(Some(hwnd), IDT_FILTER_DEBOUNCE, debounce_ms, None);
                    }
                }
                return LRESULT(0);
            } else if id == IDC_EDIT_INLINE && code == EN_KILLFOCUS_CODE {
                let should_commit = {
                    let inner = state.borrow();
                    !inner.in_modal_prompt && inner.inline_mode.is_some()
                };
                if should_commit {
                    state.borrow_mut().commit_inline_edit_inner();
                    drain_deferred_ui(&state);
                }
                return LRESULT(0);
            } else if id == IDC_EDIT_ADDRESS && code == EN_KILLFOCUS_CODE {
                let should_close = {
                    let inner = state.borrow();
                    !inner.in_modal_prompt && inner.address_editing
                };
                if should_close {
                    state.borrow_mut().set_address_editing(false);
                    flush_win_sync(&state);
                }
                return LRESULT(0);
            }
        }
        WM_NOTIFY => {
            let nm = unsafe { &*(lparam.0 as *const NMHDR) };
            if nm.idFrom == IDC_LISTVIEW {
                let res = unsafe { handle_listview_notify(&state, nm.code, lparam) };
                drain_deferred_ui(&state);
                return res;
            } else if nm.idFrom == IDC_TREEVIEW {
                let res = unsafe { handle_treeview_notify(&state, nm.code, lparam) };
                drain_deferred_ui(&state);
                return res;
            } else if nm.code == HDN_ENDTRACKW || nm.code == HDN_BEGINDRAG || nm.code == HDN_ENDDRAG
            {
                let is_lv_header = {
                    let lv = state.borrow().listview.hwnd;
                    let hdr_raw = unsafe { SendMessageW(lv, LVM_GETHEADER, None, None).0 };
                    hdr_raw != 0 && nm.hwndFrom == HWND(hdr_raw as *mut _)
                };
                if is_lv_header {
                    if nm.code == HDN_BEGINDRAG {
                        let nmh = unsafe { &*(lparam.0 as *const NMHEADERW) };
                        let allow = nmh.iItem > 0
                            && matches!(
                                state
                                    .borrow()
                                    .listview
                                    .column_at(nmh.iItem as usize)
                                    .map(|c| &c.kind),
                                Some(ActiveColumnKind::Builtin(_) | ActiveColumnKind::ShellProp(_))
                            );
                        return LRESULT(if allow { 0 } else { 1 });
                    } else if nm.code == HDN_ENDDRAG {
                        let nmh = unsafe { &*(lparam.0 as *const NMHEADERW) };
                        if nmh.iItem > 0 && !nmh.pitem.is_null() {
                            let hd = unsafe { &*nmh.pitem };
                            if (hd.mask.0 & HDI_ORDER.0) != 0 && hd.iOrder >= 0 {
                                let mut inner = state.borrow_mut();
                                let cols = inner.settings.effective_details_columns();
                                if let Some(reordered) =
                                    reorder_details_columns(&cols, nmh.iItem as usize, hd.iOrder)
                                {
                                    inner.deferred_ui =
                                        Some(DeferredUiAction::ReorderDetailsColumns(reordered));
                                    unsafe {
                                        let _ = PostMessageW(
                                            Some(hwnd),
                                            WM_APP_DRAIN_DEFERRED,
                                            WPARAM(0),
                                            LPARAM(0),
                                        );
                                    }
                                }
                            }
                        }
                        return LRESULT(1);
                    }
                    let mut inner = state.borrow_mut();
                    let dpi = inner.dpi.dpi;
                    let (map, legacy) = inner.listview.current_column_widths_map(dpi);
                    for (k, v) in map {
                        inner.settings.column_widths_dip.insert(k, v);
                    }
                    inner.settings.col_widths_dip = legacy;
                    inner.dirty_settings.col_widths_dip = true;
                    inner.request_settings_save();
                }
            }
        }
        WM_KEYDOWN => {
            let vk = (wparam.0 & 0xFFFF) as u16;
            if vk == VK_RETURN.0 && unsafe { GetFocus() } == state.borrow().listview.hwnd {
                state.borrow_mut().execute_command(Command::OpenFocused);
                drain_deferred_ui(&state);
                return LRESULT(0);
            }
        }
        WM_CLIPBOARDUPDATE_MSG => {
            {
                let mut inner = state.borrow_mut();
                if inner.self_clipboard_write {
                    inner.self_clipboard_write = false;
                } else if !inner.cut_paths.is_empty() {
                    inner.cut_paths.clear();
                    inner.pending_sync.repaint_lv = true;
                }
                inner.refresh_chrome_only();
            }
            flush_win_sync(&state);
            return LRESULT(0);
        }
        WM_APP_UNPIN => {
            state.borrow_mut().drain_pending_unpins();
            flush_win_sync(&state);
            return LRESULT(0);
        }
        WM_APP_JUMPLIST => {
            let (exe, pins, drives, again) = {
                let mut inner = state.borrow_mut();
                inner.jump_list_posted = false;
                let again = inner.jump_list_again;
                inner.jump_list_again = false;
                inner.jump_list_at = Some(Instant::now());
                let exe = std::env::current_exe().ok().map(|path| {
                    crate::model::location::WidePath::from_os_str(path.as_os_str()).to_wide_z()
                });
                (
                    exe,
                    inner.settings.pins.clone(),
                    inner.drives.clone(),
                    again,
                )
            };
            if let Some(exe) = exe {
                let folders = query_default_pinned_folders();
                if let Ok(removed) =
                    crate::shell::jumplist::commit_jump_list(&exe, &pins, &drives, &folders)
                {
                    state.borrow_mut().apply_jump_list_removals(&removed);
                }
            }
            if again {
                state.borrow_mut().schedule_jump_list(true);
            }
            flush_win_sync(&state);
            return LRESULT(0);
        }
        WM_APP_DEFER_INIT => {
            let (lv_hwnd, tv_hwnd, this_pc_hwnd) = {
                let mut inner = state.borrow_mut();
                if inner.defer_init_done {
                    return LRESULT(0);
                }
                inner.defer_init_done = true;
                unsafe {
                    let _ = KillTimer(Some(hwnd), IDT_DEFER_INIT);
                }
                inner.jobs.spawn_drives_discovery();
                inner.jobs.request_columns_catalog();
                if !inner.settings.pins_seeded {
                    inner.jobs.spawn_known_folders_discovery();
                }
                if unsafe { AddClipboardFormatListener(hwnd) }.is_ok() {
                    inner.clipboard_listener_registered = true;
                }
                (
                    inner.listview.hwnd,
                    inner.treeview.hwnd,
                    inner.this_pc_view.hwnd,
                )
            };
            // 1. ListView drop target (supports subfolder drop highlight, Alt-link, right-drag menu, auto-scroll)
            let weak_elig = Rc::downgrade(&state);
            let weak_res = Rc::downgrade(&state);
            let weak_drop = Rc::downgrade(&state);
            let dt = LcDropTarget::new_gated(
                lv_hwnd,
                Box::new(move || {
                    let Some(s_rc) = weak_elig.upgrade() else {
                        return false;
                    };
                    let Ok(s) = s_rc.try_borrow() else {
                        return false;
                    };
                    s.active_eligibility(false).can_drop
                }),
                Box::new(move |row_opt| {
                    let s_rc = weak_res.upgrade()?;
                    let s = s_rc.borrow();
                    let view = s.active_tab().committed.as_ref()?;
                    let Location::FsPath(ref cur_dir) = view.location else {
                        return None;
                    };
                    if let Some(row) = row_opt
                        && let Some(ei) = view.entry_index_at_row(row)
                        && view.snapshot.entries[ei].is_dir()
                    {
                        return Some((view.snapshot.entry_full_path(ei), true));
                    }
                    Some((cur_dir.clone(), false))
                }),
                Box::new(move |payload| {
                    let Some(s_rc) = weak_drop.upgrade() else {
                        return false;
                    };
                    let (ok, main_hwnd, has_deferred) = {
                        let mut s = s_rc.borrow_mut();
                        let ok = s.handle_drop_payload(payload);
                        (ok, s.hwnd, s.deferred_ui.is_some())
                    };
                    if has_deferred {
                        unsafe {
                            let _ = PostMessageW(
                                Some(main_hwnd),
                                WM_APP_DRAIN_DEFERRED,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                    ok
                }),
            );
            let dt_obj = windows::core::ComObject::new(dt);
            let dt_iface: windows::Win32::System::Ole::IDropTarget = dt_obj.to_interface();
            if unsafe { RegisterDragDrop(lv_hwnd, &dt_iface) }.is_ok() {
                state.borrow_mut().drop_registered = true;
            }

            // 2. TreeView drop target (pin slots + pins/drives/expanded folders)
            let w_tv_res = Rc::downgrade(&state);
            let w_tv_hover = Rc::downgrade(&state);
            let w_tv_drop = Rc::downgrade(&state);
            let tv_dt = TreeDropTarget::new(
                Box::new(|| true),
                Box::new(move |screen_pt, sources| {
                    let s_rc = w_tv_res.upgrade()?;
                    let s = s_rc.try_borrow().ok()?;
                    let mut pt = screen_pt;
                    unsafe {
                        let _ = ScreenToClient(s.treeview.hwnd, &mut pt);
                    }
                    match s.treeview.hit_test_drop_zone(pt.x, pt.y)? {
                        TreeDropZone::PinSlot {
                            slot,
                            anchor_hitem,
                            after,
                        } => {
                            if s.all_sources_known_non_dirs_in_active_tab(sources) {
                                None
                            } else {
                                Some(TreeDropTargetKind::PinSlot {
                                    slot,
                                    anchor_hitem,
                                    after,
                                })
                            }
                        }
                        TreeDropZone::FolderRow { path, hitem } => {
                            Some(TreeDropTargetKind::FolderRow { path, hitem })
                        }
                    }
                }),
                Box::new(move |hover| {
                    let Some(s_rc) = w_tv_hover.upgrade() else {
                        return;
                    };
                    let Ok(s) = s_rc.try_borrow() else {
                        return;
                    };
                    match hover {
                        Some(TreeDropTargetKind::PinSlot {
                            anchor_hitem,
                            after,
                            ..
                        }) => {
                            s.treeview.clear_drop_highlight();
                            s.treeview
                                .set_insert_mark(anchor_hitem, after, s.theme.palette.focus);
                        }
                        Some(TreeDropTargetKind::FolderRow { hitem, .. }) => {
                            s.treeview.clear_insert_mark();
                            s.treeview.set_drop_highlight(hitem);
                        }
                        None => {
                            s.treeview.clear_insert_mark();
                            s.treeview.clear_drop_highlight();
                        }
                    }
                }),
                Box::new(move |outcome| {
                    let Some(s_rc) = w_tv_drop.upgrade() else {
                        return false;
                    };
                    let (ok, main_hwnd, has_deferred) = {
                        let mut s = s_rc.borrow_mut();
                        let ok = match outcome {
                            TreeDropOutcome::PinFolders { sources, slot } => {
                                s.handle_pin_folder_drop(sources, slot)
                            }
                            TreeDropOutcome::Transfer(payload) => s.handle_drop_payload(payload),
                        };
                        (ok, s.hwnd, s.deferred_ui.is_some())
                    };
                    if has_deferred {
                        unsafe {
                            let _ = PostMessageW(
                                Some(main_hwnd),
                                WM_APP_DRAIN_DEFERRED,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                    ok
                }),
            );
            let tv_dt_iface: windows::Win32::System::Ole::IDropTarget =
                windows::core::ComObject::new(tv_dt).to_interface();
            if unsafe { RegisterDragDrop(tv_hwnd, &tv_dt_iface) }.is_ok() {
                state.borrow_mut().tree_drop_registered = true;
            }

            // 3. This PC view drop target (drive tiles)
            let w_pc_res = Rc::downgrade(&state);
            let w_pc_drop = Rc::downgrade(&state);
            let pc_dt = SimpleDropTarget::new(
                Box::new(|| true),
                Box::new(move |screen_pt| {
                    let s_rc = w_pc_res.upgrade()?;
                    let s = s_rc.try_borrow().ok()?;
                    let mut pt = screen_pt;
                    unsafe {
                        let _ = ScreenToClient(s.this_pc_view.hwnd, &mut pt);
                    }
                    s.this_pc_view.drive_root_at_client_pt(pt.x, pt.y)
                }),
                Box::new(|_| {}),
                Box::new(move |payload| {
                    let Some(s_rc) = w_pc_drop.upgrade() else {
                        return false;
                    };
                    let (ok, main_hwnd, has_deferred) = {
                        let mut s = s_rc.borrow_mut();
                        let ok = s.handle_drop_payload(payload);
                        (ok, s.hwnd, s.deferred_ui.is_some())
                    };
                    if has_deferred {
                        unsafe {
                            let _ = PostMessageW(
                                Some(main_hwnd),
                                WM_APP_DRAIN_DEFERRED,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                    ok
                }),
            );
            let pc_dt_iface: windows::Win32::System::Ole::IDropTarget =
                windows::core::ComObject::new(pc_dt).to_interface();
            if unsafe { RegisterDragDrop(this_pc_hwnd, &pc_dt_iface) }.is_ok() {
                state.borrow_mut().this_pc_drop_registered = true;
            }

            // 4. Main window chrome drop target (tabs + breadcrumb segments)
            let w_ch_res = Rc::downgrade(&state);
            let w_ch_hover = Rc::downgrade(&state);
            let w_ch_drop = Rc::downgrade(&state);
            let ch_dt = SimpleDropTarget::new(
                Box::new(|| true),
                Box::new(move |screen_pt| {
                    let s_rc = w_ch_res.upgrade()?;
                    let s = s_rc.try_borrow().ok()?;
                    let mut pt = screen_pt;
                    unsafe {
                        let _ = ScreenToClient(s.hwnd, &mut pt);
                    }
                    if let Some(tab_idx) = s.chrome.hit_test_tab(pt.x, pt.y) {
                        return s
                            .tabs
                            .get(tab_idx)
                            .and_then(|t| t.visible_location().as_fs_path().cloned());
                    }
                    if let Some((_, Location::FsPath(wp))) =
                        s.chrome.hit_test_breadcrumb(pt.x, pt.y)
                    {
                        return Some(wp);
                    }
                    None
                }),
                Box::new(move |opt_screen_pt| {
                    if let Some(s_rc) = w_ch_hover.upgrade()
                        && let Ok(mut s) = s_rc.try_borrow_mut()
                    {
                        s.update_drag_chrome_hover(opt_screen_pt);
                    }
                }),
                Box::new(move |payload| {
                    let Some(s_rc) = w_ch_drop.upgrade() else {
                        return false;
                    };
                    let (ok, main_hwnd, has_deferred) = {
                        let mut s = s_rc.borrow_mut();
                        let ok = s.handle_drop_payload(payload);
                        (ok, s.hwnd, s.deferred_ui.is_some())
                    };
                    if has_deferred {
                        unsafe {
                            let _ = PostMessageW(
                                Some(main_hwnd),
                                WM_APP_DRAIN_DEFERRED,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                    ok
                }),
            );
            let ch_dt_iface: windows::Win32::System::Ole::IDropTarget =
                windows::core::ComObject::new(ch_dt).to_interface();
            if unsafe { RegisterDragDrop(hwnd, &ch_dt_iface) }.is_ok() {
                state.borrow_mut().main_drop_registered = true;
            }
            return LRESULT(0);
        }
        WM_APP_DRAIN_DEFERRED => {
            drain_deferred_ui(&state);
            return LRESULT(0);
        }
        WM_APP_QUICKLOOK_STEP => {
            let delta = if wparam.0 == 0 { -1 } else { 1 };
            state.borrow_mut().step_quicklook(delta);
            flush_win_sync(&state);
            return LRESULT(0);
        }
        WM_APP_QUICKLOOK_OPEN => {
            {
                let mut inner = state.borrow_mut();
                inner.close_quicklook();
                inner.execute_command(Command::OpenFocused);
            }
            drain_deferred_ui(&state);
            flush_win_sync(&state);
            return LRESULT(0);
        }
        WM_APP_QUICKLOOK_CLOSE => {
            state.borrow_mut().close_quicklook();
            flush_win_sync(&state);
            return LRESULT(0);
        }
        WM_APP_OPS_DONE => {
            state.borrow_mut().handle_ops_done();
            finish_pasted_cuts(&state);
            if !state.borrow().ops_is_busy() {
                // Lets a shutdown that waited for the operation go on.
                unsafe {
                    let _ = ShutdownBlockReasonDestroy(hwnd);
                }
            }
            drain_deferred_ui(&state);
            return LRESULT(0);
        }
        WM_APP_OPS_CONFLICT => {
            let pending = {
                let inner = state.borrow();
                inner
                    .ops_sta
                    .as_ref()
                    .and_then(|ops| ops.active_transfer())
                    .and_then(|ctrl| ctrl.take_pending_conflict().map(|p| (ctrl, p)))
            };
            if let Some((ctrl, prompt)) = pending {
                state.borrow_mut().deferred_ui =
                    Some(DeferredUiAction::ResolveTransferConflict(ctrl, prompt));
                drain_deferred_ui(&state);
            }
            return LRESULT(0);
        }
        WM_APP_OPS_LOCKED => {
            let pending = {
                let inner = state.borrow();
                inner
                    .ops_sta
                    .as_ref()
                    .and_then(|ops| ops.active_transfer())
                    .and_then(|ctrl| ctrl.take_pending_locked_file().map(|p| (ctrl, p)))
            };
            if let Some((ctrl, prompt)) = pending {
                state.borrow_mut().deferred_ui =
                    Some(DeferredUiAction::ResolveLockedFile(ctrl, prompt));
                drain_deferred_ui(&state);
            }
            return LRESULT(0);
        }
        WM_APP_UPDATE_RESULT => {
            state.borrow_mut().handle_update_check_events();
            drain_deferred_ui(&state);
            return LRESULT(0);
        }
        WM_APP_UPDATE_INSTALLED => {
            let relaunch_exe = state.borrow_mut().handle_update_install_events();
            if let Some(exe) = relaunch_exe {
                let args = {
                    let mut inner = state.borrow_mut();
                    save_session(&mut inner);
                    update::relaunch_args(
                        &inner.tab_strings(),
                        inner.active_tab,
                        inner.settings_override.as_deref(),
                    )
                };
                // The new window reads its placement from the settings.
                flush_settings_outside(&state, SETTINGS_FLUSH_TIMEOUT);
                match update::relaunch(&exe, &args) {
                    Ok(()) => unsafe {
                        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    },
                    Err(err) => {
                        let mut inner = state.borrow_mut();
                        inner.status_banner_notice = None;
                        inner.deferred_ui = Some(DeferredUiAction::MessageError {
                            title: "Update failed".to_string(),
                            msg: err,
                        });
                    }
                }
            }
            drain_deferred_ui(&state);
            return LRESULT(0);
        }
        WM_APP_SAVE_SETTINGS => {
            {
                let mut inner = state.borrow_mut();
                if wparam.0 == SETTINGS_SAVE_FAILED {
                    let error = inner.settings_saver.as_ref().and_then(|s| s.last_error());
                    if let Some(error) = error {
                        let current = inner.status_banner_notice.take();
                        inner.status_banner_notice = Some(notice_with_error(current, &error));
                        inner.layout_children();
                        inner.pending_sync.repaint_main = true;
                    }
                } else {
                    inner.settings_save_posted = false;
                    submit_settings(&mut inner, false);
                }
            }
            flush_win_sync(&state);
            return LRESULT(0);
        }
        WM_APP_THIS_PC => {
            state.borrow_mut().handle_this_pc_action(wparam.0, lparam.0);
            drain_deferred_ui(&state);
            flush_win_sync(&state);
            return LRESULT(0);
        }
        WM_CLOSE => {
            if state.borrow().ops_is_busy() {
                state.borrow_mut().deferred_ui = Some(DeferredUiAction::ConfirmCloseWhileBusy);
                drain_deferred_ui(&state);
                return LRESULT(0);
            }
            // Starts saving now. `shutdown` waits for it once the window is gone.
            save_session(&mut state.borrow_mut());
        }
        WM_QUERYENDSESSION => {
            // Windows can ask from inside one of our own calls, and a panic here would answer
            // "no" and hold up the shutdown.
            if state.try_borrow().is_ok_and(|inner| inner.ops_is_busy()) {
                unsafe {
                    let _ = ShutdownBlockReasonCreate(hwnd, SHUTDOWN_BLOCK_REASON);
                }
                return LRESULT(0);
            }
            return LRESULT(1);
        }
        WM_ENDSESSION => {
            unsafe {
                let _ = ShutdownBlockReasonDestroy(hwnd);
            }
            // Zero means that the shutdown was cancelled, and the app goes on as before.
            // Otherwise Windows ends the process at any time after this returns.
            if wparam.0 != 0 {
                let saving = state
                    .try_borrow_mut()
                    .map(|mut inner| save_session(&mut inner))
                    .is_ok();
                if saving {
                    flush_settings_outside(&state, SESSION_END_FLUSH_TIMEOUT);
                }
            }
            return LRESULT(0);
        }
        WM_DESTROY => {
            let (
                lv_hwnd,
                tv_hwnd,
                pc_hwnd,
                drop_reg,
                tree_drop_reg,
                pc_drop_reg,
                main_drop_reg,
                clip_reg,
                transfer_win,
                quicklook_win,
            ) = {
                let mut inner = state.borrow_mut();
                inner.watcher.take();
                if let Some(ref m) = inner.metrics {
                    m.record("exit_ready", None, None, None, None);
                }
                (
                    inner.listview.hwnd,
                    inner.treeview.hwnd,
                    inner.this_pc_view.hwnd,
                    inner.drop_registered,
                    inner.tree_drop_registered,
                    inner.this_pc_drop_registered,
                    inner.main_drop_registered,
                    inner.clipboard_listener_registered,
                    inner.transfer_win.take(),
                    inner.quicklook.take(),
                )
            };
            if let Some(ql) = quicklook_win {
                ql.close();
            }
            if let Some(tw) = transfer_win {
                tw.close();
            }
            unsafe {
                if drop_reg {
                    let _ = RevokeDragDrop(lv_hwnd);
                }
                if tree_drop_reg {
                    let _ = RevokeDragDrop(tv_hwnd);
                }
                if pc_drop_reg {
                    let _ = RevokeDragDrop(pc_hwnd);
                }
                if main_drop_reg {
                    let _ = RevokeDragDrop(hwnd);
                }
                if clip_reg {
                    let _ = RemoveClipboardFormatListener(hwnd);
                }
                let _ = KillTimer(Some(hwnd), IDT_PENDING_OVERLAY);
                let _ = KillTimer(Some(hwnd), IDT_FILTER_DEBOUNCE);
                let _ = KillTimer(Some(hwnd), IDT_BENCH_STEP);
                let _ = KillTimer(Some(hwnd), IDT_BENCH_EXIT);
                let _ = KillTimer(Some(hwnd), IDT_DEFER_INIT);
                let _ = KillTimer(Some(hwnd), IDT_TRANSFER_SHOW);
                let _ = KillTimer(Some(hwnd), IDT_CLICK_RENAME);
                let _ = KillTimer(Some(hwnd), IDT_REFRESH_DUE);
                let prop_w: Vec<u16> = format!("{PROP_IS_BENCH_OR_TEST}\0")
                    .encode_utf16()
                    .collect();
                let _ = RemovePropW(hwnd, PCWSTR(prop_w.as_ptr()));
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = Rc::from_raw(ptr);
                PostQuitMessage(0);
            }
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe fn handle_treeview_notify(
    state: &Rc<RefCell<WindowInner>>,
    code: u32,
    lparam: LPARAM,
) -> LRESULT {
    match code {
        TVN_BEGINDRAGW => {
            let nmtv = unsafe { &*(lparam.0 as *const NMTREEVIEWW) };
            let capture_hwnd = {
                let Ok(mut inner) = state.try_borrow_mut() else {
                    return LRESULT(0);
                };
                if inner
                    .treeview
                    .pin_path_at_point(nmtv.ptDrag.x, nmtv.ptDrag.y)
                    .is_some()
                {
                    return LRESULT(0);
                }
                let hitem = nmtv.itemNew.hItem.0;
                let Some(meta) = inner.treeview.node_by_hitem(hitem) else {
                    return LRESULT(0);
                };
                if let TreeNodeKind::Pin { index, .. } = meta.kind
                    && inner.settings.pins.len() > 1
                {
                    let (slot, anchor_hitem, after) = inner
                        .treeview
                        .pin_reorder_slot_at_client_y(nmtv.ptDrag.y)
                        .unwrap_or((index, hitem, false));
                    inner.pin_drag = Some(PinDragState {
                        source_idx: index,
                        drop_slot: slot,
                    });
                    inner
                        .treeview
                        .set_insert_mark(anchor_hitem, after, inner.theme.palette.focus);
                    Some(inner.hwnd)
                } else {
                    None
                }
            };
            if let Some(main_hwnd) = capture_hwnd {
                unsafe {
                    SetCapture(main_hwnd);
                }
            }
            LRESULT(0)
        }
        TVN_ITEMEXPANDINGW => {
            let nmtv = unsafe { &*(lparam.0 as *const NMTREEVIEWW) };
            // Borrowed means that the tree is being expanded by `TreeViewController` itself, which
            // has the children already. Loading them again would be wrong.
            let Ok(mut inner) = state.try_borrow_mut() else {
                return LRESULT(0);
            };
            let jobs = Rc::clone(&inner.jobs);
            LRESULT(inner.treeview.handle_expanding(nmtv, &jobs))
        }
        TVN_ITEMEXPANDEDW => {
            let nmtv = unsafe { &*(lparam.0 as *const NMTREEVIEWW) };
            // Borrowed: see TVN_ITEMEXPANDINGW. Only the user collapses an item with TVE_COLLAPSE.
            if let Ok(mut inner) = state.try_borrow_mut() {
                inner.treeview.handle_expanded(nmtv);
            }
            LRESULT(0)
        }
        TVN_SELCHANGEDW => {
            let nmtv = unsafe { &*(lparam.0 as *const NMTREEVIEWW) };
            let Ok(mut inner) = state.try_borrow_mut() else {
                return LRESULT(0);
            };
            if inner.treeview.suppressing_sel {
                return LRESULT(0);
            }
            // Check if click was on chevron button; if so, do NOT navigate (SPEC §2)
            let mut pt = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
                let _ = ScreenToClient(inner.treeview.hwnd, &mut pt);
            }
            let mut ht = TVHITTESTINFO {
                pt,
                ..Default::default()
            };
            unsafe {
                SendMessageW(
                    inner.treeview.hwnd,
                    TVM_HITTEST,
                    None,
                    Some(LPARAM(&mut ht as *mut _ as isize)),
                );
            }
            if (ht.flags & TVHT_ONITEMBUTTON) != Default::default() {
                return LRESULT(0);
            }
            if nmtv.action == TVC_BYMOUSE
                && let Some(path) = inner.treeview.pin_path_at_point(pt.x, pt.y)
            {
                inner.queue_unpin_path(path);
                return LRESULT(0);
            }

            let hitem = nmtv.itemNew.hItem.0;
            let Some(meta) = inner.treeview.node_by_hitem(hitem).cloned() else {
                return LRESULT(0);
            };
            match meta.kind {
                TreeNodeKind::PinnedHeader => {}
                TreeNodeKind::Pin { path, .. }
                | TreeNodeKind::Drive { path, .. }
                | TreeNodeKind::Folder { path } => {
                    let active = inner.active_tab;
                    inner.start_navigation(active, Location::FsPath(path), None, None);
                }
                TreeNodeKind::ThisPc => {
                    let active = inner.active_tab;
                    inner.start_navigation(active, Location::ThisPc, None, None);
                }
                TreeNodeKind::RecycleBin => {
                    let active = inner.active_tab;
                    inner.start_navigation(active, Location::RecycleBin, None, None);
                }
                TreeNodeKind::More {
                    parent_id,
                    dir,
                    offset,
                } => {
                    inner.jobs.spawn_tree_children(parent_id, dir, offset);
                }
            }
            LRESULT(0)
        }
        NM_CLICK => {
            let Ok(mut inner) = state.try_borrow_mut() else {
                return LRESULT(0);
            };
            let pos = unsafe { GetMessagePos() };
            let mut pt = POINT {
                x: (pos & 0xFFFF) as i16 as i32,
                y: ((pos >> 16) & 0xFFFF) as i16 as i32,
            };
            unsafe {
                let _ = ScreenToClient(inner.treeview.hwnd, &mut pt);
            }
            if let Some(path) = inner.treeview.pin_path_at_point(pt.x, pt.y) {
                inner.queue_unpin_path(path);
                return LRESULT(1);
            }
            LRESULT(0)
        }
        NM_CUSTOMDRAW => {
            let cd = unsafe { &mut *(lparam.0 as *mut NMTVCUSTOMDRAW) };
            let Ok(inner) = state.try_borrow() else {
                return LRESULT(windows::Win32::UI::Controls::CDRF_DODEFAULT as isize);
            };
            LRESULT(inner.treeview.handle_custom_draw(cd, &inner.theme))
        }
        _ => LRESULT(0),
    }
}

unsafe fn handle_listview_notify(
    state: &Rc<RefCell<WindowInner>>,
    code: u32,
    lparam: LPARAM,
) -> LRESULT {
    let _ = WM_APP;
    match code {
        LVN_GETDISPINFOW => {
            let disp = unsafe { &mut *(lparam.0 as *mut NMLVDISPINFOW) };
            let Ok(mut inner) = state.try_borrow_mut() else {
                return LRESULT(0);
            };
            let dpi = inner.dpi.dpi;
            let jobs = Rc::clone(&inner.jobs);
            let WindowInner {
                ref mut listview,
                ref tabs,
                active_tab,
                ref icon_cache,
                ..
            } = *inner;
            if let Some(ref view) = tabs[active_tab].committed {
                listview.handle_get_disp_info(disp, view, icon_cache, &jobs, dpi);
            }
            LRESULT(0)
        }
        LVN_ODCACHEHINT => {
            let hint = unsafe { &*(lparam.0 as *const NMLVCACHEHINT) };
            let Ok(mut inner) = state.try_borrow_mut() else {
                return LRESULT(0);
            };
            let dpi = inner.dpi.dpi;
            let jobs = Rc::clone(&inner.jobs);
            {
                let WindowInner {
                    ref mut listview,
                    ref tabs,
                    active_tab,
                    ref icon_cache,
                    ..
                } = *inner;
                if let Some(ref view) = tabs[active_tab].committed {
                    listview.handle_cache_hint(hint, view, icon_cache, &jobs, dpi);
                }
            }
            inner.request_visible_thumbnails();
            inner.request_visible_shell_props();
            inner.sync_scroll_top_pill();
            LRESULT(0)
        }
        LVN_ENDSCROLL => {
            if let Ok(mut inner) = state.try_borrow_mut() {
                inner.cancel_pending_click_rename();
                inner.request_visible_thumbnails();
                inner.request_visible_shell_props();
                inner.sync_scroll_top_pill();
            }
            LRESULT(0)
        }
        LVN_ODFINDITEMW => {
            let find = unsafe { &*(lparam.0 as *const NMLVFINDITEMW) };
            let Ok(inner) = state.try_borrow() else {
                return LRESULT(-1);
            };
            if let Some(ref view) = inner.active_tab().committed {
                return LRESULT(inner.listview.handle_od_find_item(find, view));
            }
            LRESULT(-1)
        }
        LVN_ODSTATECHANGED => {
            let od = unsafe { &*(lparam.0 as *const NMLVODSTATECHANGE) };
            let Ok(mut inner) = state.try_borrow_mut() else {
                return LRESULT(0);
            };
            if inner.listview.suppressing_sel_events || inner.pending_sync.replaces_selection() {
                return LRESULT(0);
            }
            let idx = inner.active_tab;
            let WindowInner {
                ref listview,
                ref mut tabs,
                ..
            } = *inner;
            if let Some(ref mut view) = tabs[idx].committed {
                listview.handle_od_state_changed(od, view);
            }
            let cancel_click = inner.pending_click_rename.as_ref().is_some_and(|p| {
                p.armed
                    || inner.active_tab().committed.as_ref().is_none_or(|v| {
                        v.selected_keys.len() != 1 || !v.selected_keys.contains(&p.key)
                    })
            });
            if cancel_click {
                inner.cancel_pending_click_rename();
            }
            inner.refresh_chrome_only();
            LRESULT(0)
        }
        LVN_ITEMCHANGED => {
            let nmlv = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
            let Ok(mut inner) = state.try_borrow_mut() else {
                return LRESULT(0);
            };
            if inner.listview.suppressing_sel_events || inner.pending_sync.replaces_selection() {
                return LRESULT(0);
            }
            let idx = inner.active_tab;
            let WindowInner {
                ref listview,
                ref mut tabs,
                ..
            } = *inner;
            if let Some(ref mut view) = tabs[idx].committed {
                if nmlv.iItem == -1 {
                    listview.read_selected_rows_into_model(view);
                } else if let Some(ei) = view.entry_index_at_row(nmlv.iItem as usize) {
                    let key = view.snapshot.entry_key(ei);
                    let sel_now =
                        (nmlv.uNewState & windows::Win32::UI::Controls::LVIS_SELECTED.0) != 0;
                    let sel_old =
                        (nmlv.uOldState & windows::Win32::UI::Controls::LVIS_SELECTED.0) != 0;
                    if sel_now != sel_old {
                        if sel_now {
                            view.selected_keys.insert(key.clone());
                        } else {
                            view.selected_keys.remove(&key);
                        }
                    }
                    if (nmlv.uNewState & windows::Win32::UI::Controls::LVIS_FOCUSED.0) != 0 {
                        view.focused_key = Some(key);
                    }
                }
            }
            let cancel_click = inner.pending_click_rename.as_ref().is_some_and(|p| {
                p.armed
                    || inner.active_tab().committed.as_ref().is_none_or(|v| {
                        v.selected_keys.len() != 1
                            || !v.selected_keys.contains(&p.key)
                            || v.focused_key.as_ref() != Some(&p.key)
                    })
            });
            if cancel_click {
                inner.cancel_pending_click_rename();
            }
            inner.refresh_chrome_only();
            inner.update_quicklook_for_focused();
            LRESULT(0)
        }
        LVN_COLUMNCLICK => {
            let nmlv = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
            let col = {
                let Ok(inner) = state.try_borrow() else {
                    return LRESULT(0);
                };
                inner.listview.column_sort_at(nmlv.iSubItem.max(0) as usize)
            };
            if let Some(c) = col {
                state.borrow_mut().execute_command(Command::SortBy(c));
            } else {
                let mut inner = state.borrow_mut();
                inner.status_banner_notice = Some(
                    "Fast sorting is available for Name, Date, Type, Size, Attributes, and Extension columns."
                        .to_string(),
                );
                inner.refresh_chrome_only();
            }
            LRESULT(0)
        }
        LVN_ITEMACTIVATE => {
            let mut inner = state.borrow_mut();
            inner.cancel_pending_click_rename();
            inner.execute_command(Command::OpenFocused);
            LRESULT(0)
        }
        LVN_BEGINDRAG => {
            let mut inner = state.borrow_mut();
            inner.cancel_pending_click_rename();
            let in_flight = inner.in_flight_ops();
            let elig =
                CommandEligibility::compute_with_in_flight(inner.active_tab(), false, &in_flight);
            let sources = if elig.can_drag {
                capture_conflict_free_selection(inner.active_tab(), &in_flight, false)
                    .map(|c| c.sources)
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            drop(inner);
            if !sources.is_empty() {
                state.borrow_mut().deferred_ui = Some(DeferredUiAction::StartDrag(sources));
            }
            LRESULT(0)
        }
        NM_CLICK => {
            let nmia = unsafe { &*(lparam.0 as *const NMITEMACTIVATE) };
            let Ok(mut inner) = state.try_borrow_mut() else {
                return LRESULT(0);
            };
            if let Some(root) = inner
                .listview
                .eject_root_at_point(nmia.ptAction.x, nmia.ptAction.y)
            {
                inner.cancel_pending_click_rename();
                inner.queue_eject(root);
                drop(inner);
                drain_deferred_ui(state);
                return LRESULT(0);
            }
            let focus_in_list = unsafe { GetFocus() } == inner.listview.hwnd;
            let drag_cx = unsafe { GetSystemMetrics(SM_CXDRAG) };
            let drag_cy = unsafe { GetSystemMetrics(SM_CYDRAG) };
            let (sel_count, sole_matches) = if let (Some(p), Some(view)) = (
                inner.pending_click_rename.as_ref(),
                inner.active_tab().committed.as_ref(),
            ) {
                (
                    view.selected_keys.len(),
                    view.selected_keys.contains(&p.key),
                )
            } else {
                (0, false)
            };
            let arm = inner.pending_click_rename.as_ref().is_some_and(|p| {
                should_arm_click_rename_on_nm_click(
                    p,
                    nmia.iItem,
                    nmia.ptAction,
                    drag_cx,
                    drag_cy,
                    focus_in_list,
                    sel_count,
                    sole_matches,
                )
            });
            if arm {
                if let Some(ref mut p) = inner.pending_click_rename {
                    p.armed = true;
                }
                let delay_ms = unsafe { GetDoubleClickTime() }.clamp(250, 750);
                unsafe {
                    SetTimer(Some(inner.hwnd), IDT_CLICK_RENAME, delay_ms, None);
                }
            } else {
                inner.cancel_pending_click_rename();
            }
            LRESULT(0)
        }
        NM_RCLICK => {
            let nmia = unsafe { &*(lparam.0 as *const NMITEMACTIVATE) };
            if let Ok(mut inner) = state.try_borrow_mut() {
                let mut screen_pt = nmia.ptAction;
                unsafe {
                    let _ = ClientToScreen(inner.listview.hwnd, &mut screen_pt);
                }
                inner.sync_list_selection_for_context_click(screen_pt);
            }
            LRESULT(0)
        }
        NM_CUSTOMDRAW => {
            let cd = unsafe { &mut *(lparam.0 as *mut NMLVCUSTOMDRAW) };
            let Ok(inner) = state.try_borrow() else {
                return LRESULT(windows::Win32::UI::Controls::CDRF_DODEFAULT as isize);
            };
            let list_focus = unsafe { GetFocus() == inner.listview.hwnd } && inner.window_active;
            let res = inner.listview.handle_custom_draw(
                cd,
                &inner.theme,
                &inner.cut_paths,
                inner.active_tab().committed.as_ref(),
                list_focus,
            );
            LRESULT(res)
        }
        _ => LRESULT(0),
    }
}

/// Helper used by main loop when middle-click occurs over the ListView child HWND.
pub fn try_handle_listview_middle_click(app: &AppWindow, msg_hwnd: HWND, lparam: LPARAM) -> bool {
    let lv_hwnd = app.state.borrow().listview.hwnd;
    if msg_hwnd != lv_hwnd {
        return false;
    }
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    let mut ht = LVHITTESTINFO {
        pt: POINT { x, y },
        ..Default::default()
    };
    let row = unsafe {
        SendMessageW(
            lv_hwnd,
            LVM_HITTEST,
            None,
            Some(LPARAM(&mut ht as *mut _ as isize)),
        )
        .0
    };
    if row < 0 {
        return false;
    }
    let target = {
        let inner = app.state.borrow();
        let Some(ref view) = inner.active_tab().committed else {
            return false;
        };
        let Some(ei) = view.entry_index_at_row(row as usize) else {
            return false;
        };
        if matches!(view.location, Location::RecycleBin) {
            return false;
        }
        if view.snapshot.entries[ei].is_dir() {
            if view.snapshot.is_recursive_search() {
                Location::FsPath(view.snapshot.entry_full_path(ei))
            } else {
                middle_click_folder_location(&view.location, view.snapshot.name_slice(ei))
            }
        } else {
            let path = view.snapshot.entry_full_path(ei);
            if matches!(view.location, Location::Archive { .. }) || !is_shortcut_file(&path) {
                return false;
            }
            drop(inner);
            let mut inner = app.state.borrow_mut();
            if inner.finish_inline_edit() {
                inner.open_shortcut(path, LinkOpenIn::NewTab);
            }
            drop(inner);
            drain_deferred_ui(&app.state);
            return true;
        }
    };
    app.state.borrow_mut().open_tab(target, false);
    drain_deferred_ui(&app.state);
    true
}

/// Helper used by main loop when middle-click occurs over the TreeView child HWND.
pub fn try_handle_treeview_middle_click(app: &AppWindow, msg_hwnd: HWND, lparam: LPARAM) -> bool {
    let tv_hwnd = app.state.borrow().treeview.hwnd;
    if msg_hwnd != tv_hwnd {
        return false;
    }
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    let target = app.state.borrow().treeview.hit_test_location(x, y);
    let Some(loc) = target else {
        return false;
    };
    app.state.borrow_mut().open_tab(loc, false);
    drain_deferred_ui(&app.state);
    true
}

/// Helper used by main loop when Ctrl+MouseWheel occurs over ListView / main window.
pub fn try_handle_ctrl_mousewheel(app: &AppWindow, msg_hwnd: HWND, wparam: WPARAM) -> bool {
    if !is_key_down(VK_CONTROL.0 as i32) {
        return false;
    }
    let (main_hwnd, lv_hwnd, cur_mode) = {
        let s = app.state.borrow();
        (s.hwnd, s.listview.hwnd, s.settings.view_mode)
    };
    if msg_hwnd != lv_hwnd && msg_hwnd != main_hwnd {
        return false;
    }
    let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
    if delta == 0 {
        return false;
    }
    let modes = [
        FolderViewMode::Detailed,
        FolderViewMode::List,
        FolderViewMode::SmallIcons,
        FolderViewMode::Thumbnails,
    ];
    let cur_idx = modes.iter().position(|&m| m == cur_mode).unwrap_or(0);
    let next_idx = if delta > 0 {
        (cur_idx + 1).min(modes.len() - 1)
    } else {
        cur_idx.saturating_sub(1)
    };
    if next_idx != cur_idx {
        app.dispatch_command(Command::SetFolderView(modes[next_idx]));
    }
    true
}

fn is_runas_executable(path: &WidePath) -> bool {
    matches!(
        file_ext_lower(path).as_str(),
        "exe" | "msi" | "bat" | "cmd" | "ps1" | "msc"
    )
}

/// Types whose default verb runs them. PowerShell scripts are excluded: theirs opens an editor.
fn is_runnable_file(path: &WidePath) -> bool {
    is_runas_executable(path) && file_ext_lower(path) != "ps1"
}

fn append_run_actions(items: &mut Vec<PopupMenuEntry>, path: &WidePath) {
    if is_runnable_file(path) {
        items.push(PopupMenuItem::new(IDM_CMD_RUN, "Run").glyph(0xE768).into());
    }
    if is_runas_executable(path) {
        items.push(
            PopupMenuItem::new(IDM_CMD_RUN_AS_ADMIN, "Run as administrator")
                .glyph(0xEA18)
                .into(),
        );
    }
}

/// Compact themed single-line input prompt (for Select by Pattern & Archive Password).
fn show_text_input_modal(
    owner: HWND,
    palette: &Palette,
    title: &str,
    prompt: &str,
    initial: &str,
    is_password: bool,
) -> Option<String> {
    use std::cell::Cell;
    use std::sync::Once;
    use windows::Win32::Graphics::Gdi::{
        CLEARTYPE_QUALITY, CreateFontW, CreateSolidBrush, FONT_CHARSET, FONT_CLIP_PRECISION,
        FONT_OUTPUT_PRECISION, HBRUSH, HDC, SetBkColor,
    };
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        BS_DEFPUSHBUTTON, BS_PUSHBUTTON, DestroyWindow, DispatchMessageW, ES_AUTOHSCROLL,
        ES_PASSWORD, GetMessageW, IDCANCEL, IDOK, IsDialogMessageW, MSG, TranslateMessage,
        WINDOW_STYLE, WM_CTLCOLORBTN, WM_CTLCOLORSTATIC, WM_SETFONT, WS_EX_DLGMODALFRAME, WS_POPUP,
        WS_SYSMENU,
    };

    struct InputDlgState {
        palette: Palette,
        paper_brush: HBRUSH,
        input_brush: HBRUSH,
        accepted: Cell<bool>,
        done: Cell<bool>,
    }

    unsafe extern "system" fn input_dlg_proc(
        hwnd: HWND,
        msg: u32,
        w: WPARAM,
        l: LPARAM,
    ) -> LRESULT {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const InputDlgState;
        if ptr.is_null() {
            return unsafe { DefWindowProcW(hwnd, msg, w, l) };
        }
        let st = unsafe { &*ptr };
        match msg {
            WM_ERASEBKGND => {
                let mut rc = RECT::default();
                unsafe {
                    let _ = GetClientRect(hwnd, &mut rc);
                    FillRect(HDC(w.0 as *mut _), &rc, st.paper_brush);
                }
                LRESULT(1)
            }
            WM_CTLCOLOREDIT => {
                let hdc = HDC(w.0 as *mut _);
                unsafe {
                    SetTextColor(hdc, st.palette.text);
                    SetBkColor(hdc, st.palette.input_bg);
                }
                LRESULT(st.input_brush.0 as isize)
            }
            WM_CTLCOLORSTATIC => {
                let hdc = HDC(w.0 as *mut _);
                unsafe {
                    SetTextColor(hdc, st.palette.text);
                    SetBkColor(hdc, st.palette.page);
                }
                LRESULT(st.paper_brush.0 as isize)
            }
            WM_CTLCOLORBTN => {
                unsafe {
                    SetBkColor(HDC(w.0 as *mut _), st.palette.page);
                }
                LRESULT(st.paper_brush.0 as isize)
            }
            WM_COMMAND => {
                let id = (w.0 & 0xFFFF) as i32;
                if id == IDOK.0 {
                    st.accepted.set(true);
                    st.done.set(true);
                    return LRESULT(0);
                } else if id == IDCANCEL.0 {
                    st.accepted.set(false);
                    st.done.set(true);
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, w, l) }
            }
            WM_CLOSE => {
                st.accepted.set(false);
                st.done.set(true);
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
        }
    }

    static REG: Once = Once::new();
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
    let cls_w: Vec<u16> = "LightCommanderInputDialog\0".encode_utf16().collect();
    REG.call_once(|| {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(input_dlg_proc),
            hInstance: instance,
            hIcon: load_app_icon(false),
            hIconSm: load_app_icon(true),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            lpszClassName: PCWSTR(cls_w.as_ptr()),
            ..Default::default()
        };
        unsafe {
            RegisterClassExW(&wc);
        }
    });

    let dpi = if !owner.0.is_null() {
        let d = unsafe { GetDpiForWindow(owner) };
        if d > 0 { d } else { 96 }
    } else {
        96
    };
    let text_scale = crate::ui::theme::read_text_scale_factor();
    let s = |v: i32| ((v * dpi as i32 + 48) / 96).max(1);
    let sf = |v: i32| ((s(v) * text_scale as i32 + 50) / 100).max(1);
    let win_w = s(440);
    let win_h = s(172).max(sf(160));
    let rc = center_and_clamp_dialog(owner, win_w, win_h);

    let title_w: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
    let Ok(dlg) = (unsafe {
        CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            PCWSTR(cls_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            WS_POPUP | WINDOW_STYLE(0x00C0_0000) | WS_SYSMENU, // WS_CAPTION | WS_SYSMENU
            rc.left,
            rc.top,
            (rc.right - rc.left).max(1),
            (rc.bottom - rc.top).max(1),
            Some(owner),
            None,
            Some(instance),
            None,
        )
    }) else {
        return None;
    };

    let dark = palette.kind == ThemeKind::Dark;
    let hc = palette.kind == ThemeKind::HighContrast;
    let paper_brush = unsafe { CreateSolidBrush(palette.page) };
    let input_brush = unsafe { CreateSolidBrush(palette.input_bg) };
    let face_w: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
    let body_font = unsafe {
        CreateFontW(
            -sf(13),
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            FONT_CHARSET(1),
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            CLEARTYPE_QUALITY,
            0,
            PCWSTR(face_w.as_ptr()),
        )
    };
    apply_immersive_dark_titlebar(dlg, palette);

    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(dlg, &mut client);
    }
    let cw = client.right - client.left;
    let ch = client.bottom - client.top;
    let margin = s(16);
    let inner_w = (cw - margin * 2).max(1);

    let cls_static: Vec<u16> = "STATIC\0".encode_utf16().collect();
    let cls_edit: Vec<u16> = "EDIT\0".encode_utf16().collect();
    let cls_button: Vec<u16> = "BUTTON\0".encode_utf16().collect();
    let prompt_w: Vec<u16> = prompt.encode_utf16().chain(Some(0)).collect();
    let init_w: Vec<u16> = initial.encode_utf16().chain(Some(0)).collect();
    let ok_w: Vec<u16> = "OK\0".encode_utf16().collect();
    let cancel_w: Vec<u16> = "Cancel\0".encode_utf16().collect();

    let lbl = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_static.as_ptr()),
            PCWSTR(prompt_w.as_ptr()),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(0x0080),
            margin,
            s(14),
            inner_w,
            sf(34).max(s(32)),
            Some(dlg),
            None,
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    let mut ed_flags = ES_AUTOHSCROLL as u32;
    if is_password {
        ed_flags |= ES_PASSWORD as u32;
    }
    let edit_hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_edit.as_ptr()),
            PCWSTR(init_w.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_BORDER | WINDOW_STYLE(ed_flags),
            margin,
            s(52),
            inner_w,
            sf(24).max(s(24)),
            Some(dlg),
            Some(HMENU(4601isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    let btn_h = s(28).max(sf(26));
    let btn_y = ch - margin - btn_h;
    let btn_w = s(84);
    let gap = s(8);
    let ok_x = cw - margin - btn_w;
    let cancel_x = ok_x - gap - btn_w;

    let cancel_btn = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_button.as_ptr()),
            PCWSTR(cancel_w.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32),
            cancel_x,
            btn_y,
            btn_w,
            btn_h,
            Some(dlg),
            Some(HMENU(IDCANCEL.0 as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    let ok_btn = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_button.as_ptr()),
            PCWSTR(ok_w.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
            ok_x,
            btn_y,
            btn_w,
            btn_h,
            Some(dlg),
            Some(HMENU(IDOK.0 as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };

    for ctrl in [lbl, edit_hwnd, cancel_btn, ok_btn] {
        if !ctrl.0.is_null() {
            unsafe {
                let _ = SendMessageW(
                    ctrl,
                    WM_SETFONT,
                    Some(WPARAM(body_font.0 as usize)),
                    Some(LPARAM(0)),
                );
            }
            if !hc {
                apply_control_theme(ctrl, dark);
            }
        }
    }
    if !edit_hwnd.0.is_null() {
        unsafe {
            let _ = SendMessageW(edit_hwnd, EM_SETSEL_MSG, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
    }

    let state = InputDlgState {
        palette: *palette,
        paper_brush,
        input_brush,
        accepted: Cell::new(false),
        done: Cell::new(false),
    };
    unsafe {
        SetWindowLongPtrW(dlg, GWLP_USERDATA, &state as *const InputDlgState as isize);
    }
    let was_enabled = !owner.0.is_null() && unsafe { IsWindowEnabled(owner).as_bool() };
    if !owner.0.is_null() {
        unsafe {
            let _ = EnableWindow(owner, false);
        }
    }
    unsafe {
        let _ = ShowWindow(dlg, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(dlg);
        if !edit_hwnd.0.is_null() {
            let _ = SetFocus(Some(edit_hwnd));
        }
    }

    let mut msg = MSG::default();
    while !state.done.get() {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0).0 };
        if ret <= 0 {
            if ret == 0 {
                unsafe {
                    PostQuitMessage(msg.wParam.0 as i32);
                }
            }
            break;
        }
        if !unsafe { IsDialogMessageW(dlg, &msg).as_bool() } {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    let result = if state.accepted.get() {
        Some(get_window_text_string(edit_hwnd))
    } else {
        None
    };
    if was_enabled {
        unsafe {
            let _ = EnableWindow(owner, true);
        }
    }
    unsafe {
        SetWindowLongPtrW(dlg, GWLP_USERDATA, 0);
        let _ = DestroyWindow(dlg);
        if !owner.0.is_null() && IsWindow(Some(owner)).as_bool() {
            let _ = SetForegroundWindow(owner);
        }
        for obj in [
            HGDIOBJ(paper_brush.0),
            HGDIOBJ(input_brush.0),
            HGDIOBJ(body_font.0),
        ] {
            if !obj.0.is_null() {
                let _ = DeleteObject(obj);
            }
        }
    }
    result
}

pub fn format_window_title(loc: &Location) -> String {
    format!(
        "{} - LightCommander v{}",
        loc.edit_string(),
        env!("CARGO_PKG_VERSION")
    )
}

pub fn command_for_xbutton(xbutton: u16) -> Option<Command> {
    match xbutton {
        1 => Some(Command::Back),
        2 => Some(Command::Forward),
        _ => None,
    }
}

fn flush_win_sync(state: &Rc<RefCell<WindowInner>>) {
    let (
        hwnd_main,
        hwnd_lv,
        hwnd_this_pc,
        hwnd_tv,
        hwnd_address,
        hwnd_filter,
        hwnd_inline,
        hwnd_overlay_p,
        hwnd_overlay_s,
        hwnd_tooltip,
        old_tip_count,
        list_view_intended_visible,
        this_pc_intended_visible,
        (top_bars_end, status_bar_start),
        mut sync,
    ) = {
        let Ok(mut inner) = state.try_borrow_mut() else {
            return;
        };
        if inner.pending_sync.is_empty() {
            return;
        }
        let sync = std::mem::take(&mut inner.pending_sync);
        if sync.lv_sync.is_some() {
            // Until it is applied below, the control's rows may not be those of the model.
            inner.listview.suppressing_sel_events = true;
        }
        (
            inner.hwnd,
            inner.listview.hwnd,
            inner.this_pc_view.hwnd,
            inner.treeview.hwnd,
            inner.edit_address,
            inner.edit_filter,
            inner.edit_inline,
            inner.btn_overlay_primary,
            inner.btn_overlay_secondary,
            inner.tooltip,
            inner.tooltip_count,
            inner.list_view_intended_visible,
            inner.this_pc_intended_visible,
            // The lines between the bars and the list belong to the bars.
            (inner.chrome.content_top, inner.chrome.status_top - 1),
            sync,
        )
    };

    if let Some(title) = sync.title {
        let w: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let _ = SetWindowTextW(hwnd_main, PCWSTR(w.as_ptr()));
        }
    }

    if let Some(addr_text) = sync.address_edit_text {
        let w: Vec<u16> = addr_text.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let _ = SetWindowTextW(hwnd_address, PCWSTR(w.as_ptr()));
        }
    }

    if let Some(lay) = sync.layout {
        let pos_show = |h: HWND, r: RECT, top: bool| {
            let w = (r.right - r.left).max(0);
            let h_px = (r.bottom - r.top).max(0);
            let insert_after = if top { Some(HWND_TOP) } else { None };
            let mut flags = SWP_NOACTIVATE | SWP_SHOWWINDOW;
            if !top {
                flags |= SWP_NOZORDER;
            }
            unsafe {
                let _ = SetWindowPos(h, insert_after, r.left, r.top, w, h_px, flags);
            }
        };

        if let Some(tr) = lay.tree_rect {
            pos_show(hwnd_tv, tr, false);
        } else {
            show_hwnd(hwnd_tv, false);
        }

        move_hwnd(
            hwnd_lv,
            lay.lv_rect.left,
            lay.lv_rect.top,
            lay.lv_rect.right - lay.lv_rect.left,
            lay.lv_rect.bottom - lay.lv_rect.top,
        );
        move_hwnd(
            hwnd_this_pc,
            lay.lv_rect.left,
            lay.lv_rect.top,
            lay.lv_rect.right - lay.lv_rect.left,
            lay.lv_rect.bottom - lay.lv_rect.top,
        );
        if sync.lv_visible.is_none() {
            show_hwnd(hwnd_lv, list_view_intended_visible);
        }
        if sync.this_pc_visible.is_none() {
            show_hwnd(hwnd_this_pc, this_pc_intended_visible);
        }

        if let Some(ar) = lay.addr_rect {
            pos_show(hwnd_address, ar, true);
        } else {
            show_hwnd(hwnd_address, false);
        }

        if let Some(fr) = lay.filter_rect {
            pos_show(hwnd_filter, fr, false);
        } else {
            show_hwnd(hwnd_filter, false);
        }

        move_hwnd(
            hwnd_overlay_p,
            lay.overlay_primary_rect.left,
            lay.overlay_primary_rect.top,
            lay.overlay_primary_rect.right - lay.overlay_primary_rect.left,
            lay.overlay_primary_rect.bottom - lay.overlay_primary_rect.top,
        );
        move_hwnd(
            hwnd_overlay_s,
            lay.overlay_secondary_rect.left,
            lay.overlay_secondary_rect.top,
            lay.overlay_secondary_rect.right - lay.overlay_secondary_rect.left,
            lay.overlay_secondary_rect.bottom - lay.overlay_secondary_rect.top,
        );

        if !lay.filter_cue.is_empty() {
            let cw: Vec<u16> = lay.filter_cue.encode_utf16().chain(Some(0)).collect();
            unsafe {
                let _ = SendMessageW(
                    hwnd_filter,
                    EM_SETCUEBANNER_MSG,
                    Some(WPARAM(1)),
                    Some(LPARAM(cw.as_ptr() as isize)),
                );
            }
        }

        apply_column_widths(hwnd_lv, &lay.col_widths);

        let new_count = lay.buttons_for_tips.len();
        for (idx, (rect, tip)) in lay.buttons_for_tips.into_iter().enumerate() {
            let mut w: Vec<u16> = tip.encode_utf16().chain(Some(0)).collect();
            let ti = TTTOOLINFOW {
                cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32,
                uFlags: TTF_SUBCLASS,
                hwnd: hwnd_main,
                uId: idx + 1,
                rect,
                lpszText: PWSTR(w.as_mut_ptr()),
                ..Default::default()
            };
            unsafe {
                if idx < old_tip_count {
                    let _ = SendMessageW(
                        hwnd_tooltip,
                        TTM_NEWTOOLRECTW,
                        None,
                        Some(LPARAM(&ti as *const _ as isize)),
                    );
                    let _ = SendMessageW(
                        hwnd_tooltip,
                        TTM_UPDATETIPTEXTW,
                        None,
                        Some(LPARAM(&ti as *const _ as isize)),
                    );
                } else {
                    let _ = SendMessageW(
                        hwnd_tooltip,
                        TTM_ADDTOOLW,
                        None,
                        Some(LPARAM(&ti as *const _ as isize)),
                    );
                }
            }
        }
        for idx in new_count..old_tip_count {
            let ti = TTTOOLINFOW {
                cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32,
                hwnd: hwnd_main,
                uId: idx + 1,
                ..Default::default()
            };
            unsafe {
                let _ = SendMessageW(
                    hwnd_tooltip,
                    TTM_DELTOOLW,
                    None,
                    Some(LPARAM(&ti as *const _ as isize)),
                );
            }
        }
        state.borrow_mut().tooltip_count = new_count;
    }

    if let Some(vis) = sync.lv_visible {
        unsafe {
            let _ = ShowWindow(hwnd_lv, if vis { SW_SHOW } else { SW_HIDE });
        }
    }

    if let Some(vis) = sync.this_pc_visible {
        unsafe {
            let _ = ShowWindow(hwnd_this_pc, if vis { SW_SHOW } else { SW_HIDE });
        }
    }

    if let Some((label, vis)) = sync.overlay_primary {
        let w: Vec<u16> = label.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let _ = SetWindowTextW(hwnd_overlay_p, PCWSTR(w.as_ptr()));
            let _ = ShowWindow(hwnd_overlay_p, if vis { SW_SHOW } else { SW_HIDE });
        }
    }

    if let Some((label, vis)) = sync.overlay_secondary {
        let w: Vec<u16> = label.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let _ = SetWindowTextW(hwnd_overlay_s, PCWSTR(w.as_ptr()));
            let _ = ShowWindow(hwnd_overlay_s, if vis { SW_SHOW } else { SW_HIDE });
        }
    }

    if let Some(lv_sync) = sync.lv_sync {
        if let Some(sort) = lv_sync.sort {
            let active_cols = state.borrow().listview.active_columns.clone();
            apply_sort_header(hwnd_lv, sort, &active_cols);
        }
        apply_virtual_count_and_selection(
            hwnd_lv,
            lv_sync.count,
            lv_sync.invalidate,
            lv_sync.reset_scroll,
            lv_sync.selection.as_ref(),
        );
        state.borrow_mut().listview.suppressing_sel_events = false;
        {
            let mut inner = state.borrow_mut();
            inner.request_visible_thumbnails();
            inner.request_visible_shell_props();
            if inner.sync_scroll_top_pill() {
                sync.repaint_main = true;
            }
        }
    }

    if sync.inline_hide {
        unsafe {
            let _ = ShowWindow(hwnd_inline, SW_HIDE);
        }
    }

    if let Some((rect, initial_text, sel_start, sel_end)) = sync.inline_show {
        let w: Vec<u16> = initial_text.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let _ = SetWindowTextW(hwnd_inline, PCWSTR(w.as_ptr()));
            let _ = SetWindowPos(
                hwnd_inline,
                Some(HWND_TOP),
                rect.left,
                rect.top,
                (rect.right - rect.left).max(16),
                (rect.bottom - rect.top).max(16),
                SWP_SHOWWINDOW,
            );
            let _ = SetFocus(Some(hwnd_inline));
            let _ = SendMessageW(
                hwnd_inline,
                EM_SETSEL_MSG,
                Some(WPARAM(sel_start)),
                Some(LPARAM(sel_end as isize)),
            );
        }
    }

    if let Some(focus_hwnd) = sync.focus_target {
        unsafe {
            let _ = SetFocus(Some(focus_hwnd));
            if focus_hwnd == hwnd_address {
                let _ = SendMessageW(
                    hwnd_address,
                    EM_SETSEL_MSG,
                    Some(WPARAM(0)),
                    Some(LPARAM(-1)),
                );
            }
        }
        if focus_hwnd == hwnd_main {
            announce_focused_chrome_button(state);
        }
    }

    if sync.repaint_main {
        unsafe {
            let _ = InvalidateRect(Some(hwnd_main), None, false);
        }
    } else {
        let mut client = RECT::default();
        let _ = unsafe { GetClientRect(hwnd_main, &mut client) };
        let top_bars = RECT {
            bottom: top_bars_end,
            ..client
        };
        let status_bar = RECT {
            top: status_bar_start,
            ..client
        };
        for (repaint, bar) in [
            (sync.repaint_top_bars, top_bars),
            (sync.repaint_status_bar, status_bar),
        ] {
            if repaint {
                let _ = unsafe { InvalidateRect(Some(hwnd_main), Some(&bar), false) };
            }
        }
    }
    if sync.repaint_lv {
        unsafe {
            let _ = InvalidateRect(Some(hwnd_lv), None, false);
        }
    }
    if sync.repaint_this_pc {
        unsafe {
            let _ = InvalidateRect(Some(hwnd_this_pc), None, false);
        }
    }
    if sync.repaint_tv {
        unsafe {
            let _ = InvalidateRect(Some(hwnd_tv), None, false);
        }
    }
    if sync.repaint_filter {
        unsafe {
            let _ = InvalidateRect(Some(hwnd_filter), None, false);
        }
    }
    if sync.force_update_window {
        unsafe {
            let _ = UpdateWindow(hwnd_lv);
            let _ = UpdateWindow(hwnd_main);
        }
    }
    if let Some(ql) = sync.close_quicklook {
        ql.close();
    }
    if let Some(tw) = sync.close_transfer_win {
        tw.close();
    }
}

/// The name of an archive member without its folders.
fn inner_leaf(inner: &str) -> &str {
    inner.rsplit('/').next().unwrap_or(inner)
}

fn push_unique_wide_path_ci(list: &mut Vec<WidePath>, path: WidePath) {
    if !list
        .iter()
        .any(|p| eq_ignore_ascii_case_u16(p.as_slice(), path.as_slice()))
    {
        list.push(path);
    }
}

fn locations_equal_ci(a: &Location, b: &Location) -> bool {
    match (a, b) {
        (Location::ThisPc, Location::ThisPc) => true,
        (Location::RecycleBin, Location::RecycleBin) => true,
        (Location::FsPath(pa), Location::FsPath(pb)) => {
            eq_ignore_ascii_case_u16(pa.as_slice(), pb.as_slice())
        }
        (
            Location::Archive {
                archive: aa,
                inner: ia,
            },
            Location::Archive {
                archive: ab,
                inner: ib,
            },
        ) => eq_ignore_ascii_case_u16(aa.as_slice(), ab.as_slice()) && ia.eq_ignore_ascii_case(ib),
        _ => false,
    }
}

fn is_existing_dir(wp: &WidePath) -> bool {
    let ext = wp.to_extended_wide_z();
    let attrs = unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) };
    attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0
}

fn is_existing_file(wp: &WidePath) -> bool {
    let ext = wp.to_extended_wide_z();
    let attrs = unsafe { GetFileAttributesW(PCWSTR(ext.as_ptr())) };
    attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_DIRECTORY.0) == 0
}

fn resolve_reopen_location(loc: &Location) -> (Location, Option<String>) {
    match loc {
        Location::RecycleBin => return (Location::RecycleBin, None),
        Location::ThisPc => return (Location::ThisPc, None),
        Location::Archive { archive, .. } => {
            if is_existing_file(archive) {
                return (loc.clone(), None);
            }
            if let Some(parent) = archive.parent()
                && is_existing_dir(&parent)
            {
                return (
                    Location::FsPath(parent),
                    Some("Original archive missing; reopened parent folder.".to_string()),
                );
            }
            return (
                Location::ThisPc,
                Some("Original archive missing; reopened This PC.".to_string()),
            );
        }
        Location::FsPath(_) => {}
    }
    let Location::FsPath(wp) = loc else {
        unreachable!();
    };
    if is_existing_dir(wp) {
        return (Location::FsPath(wp.clone()), None);
    }
    let mut cur = wp.parent();
    while let Some(anc) = cur {
        if is_existing_dir(&anc) {
            let notice = format!(
                "Original folder missing; reopened \"{}\".",
                anc.display_name()
            );
            return (Location::FsPath(anc), Some(notice));
        }
        cur = anc.parent();
    }
    (
        Location::ThisPc,
        Some("Original folder missing; reopened This PC.".to_string()),
    )
}

fn picker_badge_for_candidate(
    c: &PickerCandidate,
    child_dir_keys: &HashSet<String>,
) -> &'static str {
    match c.source {
        PickerSourceKind::TypedPath => "Path",
        PickerSourceKind::OpenTab => "Open tab",
        PickerSourceKind::Pin => "Pinned",
        PickerSourceKind::Parent => {
            if child_dir_keys.contains(&c.detail.to_lowercase()) {
                "Folder"
            } else {
                "Ancestor"
            }
        }
        PickerSourceKind::Recent => "Recent",
    }
}

fn new_snapshot_for(target: &Location) -> DirSnapshot {
    match target {
        Location::ThisPc => DirSnapshot::new(Arc::new(WidePath::from_str_lossless("This PC"))),
        Location::RecycleBin => DirSnapshot::new_recycle_bin(),
        Location::FsPath(wp) | Location::Archive { archive: wp, .. } => {
            DirSnapshot::new(Arc::new(wp.clone()))
        }
    }
}

/// Whether two complete listings of one folder hold the same items, in the same order on disk.
fn same_listing(a: &DirSnapshot, b: &DirSnapshot) -> bool {
    a.is_complete
        && b.is_complete
        && a.rel_dirs.is_none()
        && b.rel_dirs.is_none()
        && a.entries.len() == b.entries.len()
        && a.truncated_reason == b.truncated_reason
        && a.name_arena == b.name_arena
        && a.created_ft == b.created_ft
        && a.accessed_ft == b.accessed_ft
        && a.recycle_meta == b.recycle_meta
        && a.entries.iter().zip(&b.entries).all(|(x, y)| {
            x.name_offset == y.name_offset
                && x.name_len == y.name_len
                && x.attrs == y.attrs
                && x.reparse_tag == y.reparse_tag
                && x.size == y.size
                && x.modified_ft == y.modified_ft
        })
}

/// Replace the view's listing by a newer one of the same folder. Selection, focus and scroll
/// position stay on the same items. If the focused or the topmost item is gone, the one that is
/// now in its row takes over. In a list that was empty, the first item gets the focus.
fn swap_listing(
    view: &mut CommittedView,
    snapshot: Arc<DirSnapshot>,
    ordered_indices: Vec<u32>,
    stats: ProjectionStats,
) {
    let row_of = |view: &CommittedView, key: &EntryKey| {
        view.ordered_indices
            .iter()
            .position(|&ei| view.snapshot.entry_key_matches(ei as usize, key))
    };
    let was_empty = view.ordered_indices.is_empty();
    let old_rows = [&view.focused_key, &view.top_anchor_key]
        .map(|key| key.as_ref().and_then(|k| row_of(view, k)));
    view.base_sorted = stats
        .made_for
        .clone()
        .filter(|_| view.filter_text.is_empty() && snapshot.is_complete)
        .map(|made_for| (made_for, Arc::new(ordered_indices.clone())));
    view.snapshot = snapshot;
    view.ordered_indices = ordered_indices;
    view.stats = stats;
    prune_selected_keys_to_visible(
        &view.snapshot,
        &view.ordered_indices,
        view.stats.total_visible,
        true,
        &mut view.selected_keys,
    );
    let keep_or_replace = |key: &Option<EntryKey>, old_row: Option<usize>| {
        let key = key.as_ref()?;
        if row_of(view, key).is_some() {
            return Some(key.clone());
        }
        let row = old_row?.min(view.ordered_indices.len().checked_sub(1)?);
        let entry = view.entry_index_at_row(row)?;
        Some(view.snapshot.entry_key(entry))
    };
    let focused = keep_or_replace(&view.focused_key, old_rows[0]);
    let anchor = keep_or_replace(&view.top_anchor_key, old_rows[1]);
    let first = || {
        view.entry_index_at_row(0)
            .map(|entry| view.snapshot.entry_key(entry))
    };
    view.focused_key = if was_empty {
        focused.or_else(first)
    } else {
        focused
    };
    view.top_anchor_key = anchor;
}

/// Re-read the tab's folder, keeping its filter and sort, with only `key` selected and in view.
fn reveal_refresh_state(tab: &TabState, key: EntryKey) -> InPlaceRefreshState {
    InPlaceRefreshState {
        history_cursor: tab.history_cursor,
        filter_text: tab.saved_filter.clone(),
        sort: tab.committed.as_ref().map_or(tab.saved_sort, |v| v.sort),
        selected_keys: HashSet::from([key.clone()]),
        focused_key: Some(key),
        top_anchor_key: None,
        keep_focused_visible: true,
    }
}

fn should_skip_history_on_refresh(refresh: &InPlaceRefreshState, history_is_empty: bool) -> bool {
    refresh.history_cursor.is_some() || !history_is_empty
}

fn history_truncation_notice(selection_truncated: bool) -> Option<&'static str> {
    if selection_truncated {
        Some("Selection exceeded 256 items and was partially restored.")
    } else {
        None
    }
}

fn resolve_folder_sort_for_target(settings: &Settings, target: &Location) -> SortSpec {
    match target {
        Location::FsPath(wp) => get_folder_sort(settings, wp).unwrap_or(settings.default_sort),
        Location::RecycleBin => SortSpec {
            column: SortColumn::DateModified,
            direction: SortDirection::Descending,
        },
        Location::ThisPc | Location::Archive { .. } => settings.default_sort,
    }
}

fn build_closed_tab_record(t: &TabState) -> ClosedTabRecord {
    if let Some(ref v) = t.committed {
        ClosedTabRecord {
            location: v.location.clone(),
            sort: v.sort,
            filter_text: v.filter_text.clone(),
            show_hidden: v.show_hidden,
            focused_key: v.focused_key.clone(),
        }
    } else {
        ClosedTabRecord {
            location: t.visible_location().clone(),
            sort: t.saved_sort,
            filter_text: t.saved_filter.clone(),
            show_hidden: t.saved_show_hidden,
            focused_key: t.saved_focused_key.clone(),
        }
    }
}

fn compute_tab_reorder(
    len: usize,
    active: usize,
    source_idx: usize,
    drop_idx: usize,
) -> Option<(usize, usize)> {
    if len <= 1 || source_idx >= len || drop_idx > len {
        return None;
    }
    if drop_idx == source_idx || drop_idx == source_idx + 1 {
        return None;
    }
    let insert_idx = if drop_idx > source_idx {
        drop_idx - 1
    } else {
        drop_idx
    };
    let new_active = if active == source_idx {
        insert_idx
    } else if source_idx < active && active <= insert_idx {
        active - 1
    } else if insert_idx <= active && active < source_idx {
        active + 1
    } else {
        active
    };
    Some((insert_idx, new_active))
}

fn append_tree_folder_actions(
    items: &mut Vec<PopupMenuEntry>,
    lf_avail: bool,
    lf_icon: Option<isize>,
    ev_avail: bool,
    ev_icon: Option<isize>,
) {
    if lf_avail {
        items.push(
            PopupMenuItem::new(IDM_TREE_LIGHTFRAME, "Open folder in LightFrame")
                .app_icon(lf_icon, 0xEB9F)
                .into(),
        );
    }
    if ev_avail {
        items.push(
            PopupMenuItem::new(IDM_TREE_EVERYTHING, "Open folder in Everything")
                .app_icon(ev_icon, 0xE721)
                .into(),
        );
    }
    items.push(
        PopupMenuItem::new(IDM_TREE_OPEN_TERMINAL, "Open terminal here")
            .glyph(0xE756)
            .into(),
    );
    items.push(
        PopupMenuItem::new(IDM_TREE_COPY_PATH, "Copy folder path")
            .glyph(0xE71B)
            .into(),
    );
    items.push(
        PopupMenuItem::new(IDM_TREE_SHOW_EXPLORER, "Show in File Explorer")
            .glyph(0xEC50)
            .into(),
    );
    items.push(
        PopupMenuItem::new(IDM_TREE_PROPS, "Properties")
            .glyph(0xE946)
            .into(),
    );
}

fn should_route_empty_folder_paste(
    focus_is_main_or_null: bool,
    focus_is_edit: bool,
    lv_visible: bool,
    this_pc_visible: bool,
) -> bool {
    focus_is_main_or_null && !focus_is_edit && !lv_visible && !this_pc_visible
}

#[cfg(test)]
mod window_helper_tests {
    use super::*;
    use crate::model::entry::{DirSnapshot, EntryRecord, compute_ext_offset};
    use crate::model::filter::build_projection;
    use crate::model::location::WidePath;
    use crate::model::tab::HistoryEntry;

    fn make_test_view(path: &str, count: usize, selected_count: usize) -> CommittedView {
        let wp = WidePath::from_str_lossless(path);
        let mut snap = DirSnapshot::new(Arc::new(wp.clone()));
        for i in 0..count {
            let name: Vec<u16> = format!("item_{i:04}.txt").encode_utf16().collect();
            let off = snap.name_arena.len() as u32;
            snap.name_arena.extend_from_slice(&name);
            snap.entries.push(EntryRecord {
                name_offset: off,
                name_len: name.len() as u16,
                ext_offset: compute_ext_offset(&name, false),
                attrs: 0x80,
                reparse_tag: 0,
                size: 100 + i as u64,
                modified_ft: 1,
            });
        }
        snap.is_complete = true;
        let snap = Arc::new(snap);
        let (ordered_indices, stats) = build_projection(&snap, "", true, SortSpec::default());
        let mut selected_keys = HashSet::new();
        for i in 0..selected_count.min(count) {
            selected_keys.insert(snap.entry_key(i));
        }
        CommittedView {
            location: Location::FsPath(wp),
            snapshot: snap,
            ordered_indices,
            base_sorted: None,
            stats,
            sort: SortSpec::default(),
            filter_text: String::new(),
            show_hidden: true,
            selected_keys,
            focused_key: None,
            top_anchor_key: None,
            keep_focused_visible: true,
            is_streaming: false,
            is_dirty: false,
        }
    }

    #[test]
    fn title_shows_full_path_and_this_pc() {
        let ver = env!("CARGO_PKG_VERSION");
        assert_eq!(
            format_window_title(&Location::ThisPc),
            format!("This PC - LightCommander v{ver}")
        );
        assert_eq!(
            format_window_title(&Location::FsPath(WidePath::from_str_lossless(
                r"D:\Backup\AppData\npm-cache"
            ))),
            format!(r"D:\Backup\AppData\npm-cache - LightCommander v{ver}")
        );
    }

    #[test]
    fn xbutton_maps_back_and_forward() {
        assert_eq!(command_for_xbutton(1), Some(Command::Back));
        assert_eq!(command_for_xbutton(2), Some(Command::Forward));
        assert_eq!(command_for_xbutton(0), None);
        assert_eq!(command_for_xbutton(5), None);
    }

    #[test]
    fn take_loop_drops_refmut_before_body_borrows() {
        let cell = RefCell::new((Some(10usize), 0usize));
        loop {
            let item = cell.borrow_mut().0.take();
            let Some(v) = item else {
                break;
            };
            let current_sum = cell.borrow().1;
            cell.borrow_mut().1 = current_sum + v;
            if v == 10 {
                cell.borrow_mut().0 = Some(5);
            }
        }
        assert_eq!(cell.borrow().1, 15);
    }

    #[test]
    fn in_place_refresh_preserves_forward_history_and_full_selection() {
        let mut tab = TabState::new(
            1,
            Location::FsPath(WidePath::from_str_lossless(r"C:\A")),
            SortSpec::default(),
            true,
        );
        tab.record_committed_history(HistoryEntry {
            location: Location::FsPath(WidePath::from_str_lossless(r"C:\A")),
            filter_text: String::new(),
            sort: SortSpec::default(),
            focused_key: None,
            top_anchor_key: None,
            keep_focused_visible: true,
            selection_sample: Vec::new(),
            selection_truncated: false,
        });
        tab.record_committed_history(HistoryEntry {
            location: Location::FsPath(WidePath::from_str_lossless(r"C:\B")),
            filter_text: String::new(),
            sort: SortSpec::default(),
            focused_key: None,
            top_anchor_key: None,
            keep_focused_visible: true,
            selection_sample: Vec::new(),
            selection_truncated: false,
        });
        // Navigate Back to A -> Forward B must remain available after F5 in-place refresh
        tab.history_cursor = Some(0);
        assert!(tab.can_go_forward());

        let view = make_test_view(r"C:\A", 300, 280);
        let refresh = InPlaceRefreshState {
            history_cursor: tab.history_cursor,
            filter_text: "item_".to_string(),
            sort: SortSpec {
                column: SortColumn::Size,
                direction: SortDirection::Descending,
            },
            selected_keys: view.selected_keys.clone(),
            focused_key: Some(view.snapshot.entry_key(5)),
            top_anchor_key: Some(view.snapshot.entry_key(2)),
            keep_focused_visible: true,
        };
        assert_eq!(refresh.selected_keys.len(), 280);
        assert!(should_skip_history_on_refresh(
            &refresh,
            tab.history.is_empty()
        ));
        assert_eq!(tab.history.len(), 2);
        assert!(tab.can_go_forward());
    }

    #[test]
    fn selection_over_256_produces_truncation_notice() {
        let mut tab = TabState::new(
            1,
            Location::FsPath(WidePath::from_str_lossless(r"C:\Big")),
            SortSpec::default(),
            true,
        );
        tab.committed = Some(make_test_view(r"C:\Big", 300, 270));
        let he = tab.snapshot_for_history().expect("history entry");
        assert!(he.selection_truncated);
        assert_eq!(he.selection_sample.len(), MAX_HISTORY_SELECTION_KEYS);
        assert_eq!(
            history_truncation_notice(he.selection_truncated),
            Some("Selection exceeded 256 items and was partially restored.")
        );
        assert_eq!(history_truncation_notice(false), None);
    }

    #[test]
    fn tab_drag_reorder_index_math_tracks_active_tab() {
        // No-ops when dropping adjacent to source
        assert_eq!(compute_tab_reorder(3, 0, 0, 0), None);
        assert_eq!(compute_tab_reorder(3, 0, 0, 1), None);
        assert_eq!(compute_tab_reorder(3, 1, 1, 1), None);
        assert_eq!(compute_tab_reorder(3, 1, 1, 2), None);

        // [A*, B, C] -> drag A(0) to end(3) => [B, C, A*], active=2
        assert_eq!(compute_tab_reorder(3, 0, 0, 3), Some((2, 2)));
        // [A, B*, C] -> drag A(0) between B & C (drop=2) => [B*, A, C], active=0
        assert_eq!(compute_tab_reorder(3, 1, 0, 2), Some((1, 0)));
        // [A, B*, C] -> drag C(2) before A (drop=0) => [C, A, B*], active=2
        assert_eq!(compute_tab_reorder(3, 1, 2, 0), Some((0, 2)));
        // [A, B*, C, D] -> drag D(3) between A & B (drop=1) => [A, D, B*, C], active=2
        assert_eq!(compute_tab_reorder(4, 1, 3, 1), Some((1, 2)));
    }

    #[test]
    fn closed_tab_record_and_reopen_fallback() {
        let dir = std::env::temp_dir().join(format!(
            "lc-reopen-test-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let missing = dir.join("missing_child");
        std::fs::create_dir_all(&dir).unwrap();

        let dir_wp = WidePath::from_os_str(dir.as_os_str());
        let missing_wp = WidePath::from_os_str(missing.as_os_str());

        let mut tab = TabState::new(
            7,
            Location::FsPath(missing_wp.clone()),
            SortSpec {
                column: SortColumn::DateModified,
                direction: SortDirection::Descending,
            },
            true,
        );
        tab.saved_filter = "report".to_string();
        let fk = EntryKey::from_slice(&"a.txt".encode_utf16().collect::<Vec<u16>>());
        tab.saved_focused_key = Some(fk.clone());

        let rec = build_closed_tab_record(&tab);
        assert_eq!(rec.location, Location::FsPath(missing_wp));
        assert_eq!(rec.sort.column, SortColumn::DateModified);
        assert_eq!(rec.filter_text, "report");
        assert!(rec.show_hidden);
        assert_eq!(rec.focused_key, Some(fk));

        let (resolved, notice) = resolve_reopen_location(&rec.location);
        assert_eq!(resolved, Location::FsPath(dir_wp));
        assert!(notice.is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn per_folder_sort_lookup_falls_back_to_default() {
        let mut settings = Settings::default();
        let custom_dir = WidePath::from_str_lossless(r"C:\Projects\Custom");
        let other_dir = WidePath::from_str_lossless(r"C:\Projects\Other");
        let custom_sort = SortSpec {
            column: SortColumn::Size,
            direction: SortDirection::Descending,
        };
        set_folder_sort(&mut settings, &custom_dir, custom_sort);

        let custom_loc = Location::FsPath(custom_dir);
        let resolved_sort = resolve_folder_sort_for_target(&settings, &custom_loc);
        assert_eq!(resolved_sort, custom_sort);
        let new_tab = TabState::new(9, custom_loc, resolved_sort, settings.show_hidden);
        assert_eq!(new_tab.saved_sort, custom_sort);
        assert_eq!(
            resolve_folder_sort_for_target(&settings, &Location::FsPath(other_dir)),
            settings.default_sort
        );
        assert_eq!(
            resolve_folder_sort_for_target(&settings, &Location::ThisPc),
            settings.default_sort
        );
    }

    #[test]
    fn reveal_refresh_selects_only_the_new_item_and_keeps_filter_sort_and_history() {
        let mut view = make_test_view(r"C:\Work", 5, 3);
        view.top_anchor_key = Some(view.snapshot.entry_key(4));
        view.keep_focused_visible = false;
        view.sort = SortSpec {
            column: SortColumn::DateModified,
            direction: SortDirection::Descending,
        };
        let sort = view.sort;
        let mut tab = TabState::new(1, view.location.clone(), SortSpec::default(), false);
        tab.committed = Some(view);
        tab.history_cursor = Some(2);
        tab.saved_filter = "item".to_string();

        let key = EntryKey::from_slice(&"item_new.txt".encode_utf16().collect::<Vec<u16>>());
        let refresh = reveal_refresh_state(&tab, key.clone());
        assert_eq!(refresh.selected_keys, HashSet::from([key.clone()]));
        assert_eq!(refresh.focused_key, Some(key));
        assert_eq!(refresh.top_anchor_key, None);
        assert!(refresh.keep_focused_visible);
        assert_eq!(refresh.sort, sort);
        assert_eq!(refresh.filter_text, "item");
        assert_eq!(refresh.history_cursor, Some(2));
        assert!(should_skip_history_on_refresh(&refresh, false));
    }

    /// Waits for the file worker and handles its results without window messages.
    fn finish_file_worker(inner: &mut WindowInner) {
        let deadline = Instant::now() + 3 * REFRESH_WAIT_MAX;
        while inner.ops_is_busy() {
            assert!(Instant::now() < deadline, "the operation did not finish");
            std::thread::sleep(Duration::from_millis(1));
        }
        inner.handle_ops_done();
    }

    /// Drives `perform_undo` and `perform_redo` on a real, hidden window whose messages are never
    /// pumped. Undoing an untouched new file is left out: it would use the user's Recycle Bin.
    #[test]
    fn undo_and_redo_drop_permanent_refusals_and_keep_temporary_ones() {
        use std::os::windows::fs::OpenOptionsExt;

        let root = std::env::temp_dir().join(format!(
            "lc-undo-window-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let work_wp = WidePath::from_os_str(work.as_os_str());
        let app = AppWindow::create_and_show(LaunchOptions {
            initial_location: Some(Location::FsPath(work_wp.clone())),
            select_entry: None,
            limits: crate::model::entry::StorageLimits::default(),
            fake_mode: None,
            bench_actions: Vec::new(),
            bench_exit_after_settled_ms: None,
            metrics: None,
            settings_override: Some(root.join("settings.json")),
            theme_override: Some(ThemeKind::Light),
            size_override: Some((900, 600)),
            relaunch_tabs: RelaunchTabs::default(),
            shell_integrations: false,
        })
        .unwrap();
        {
            let mut inner = app.state.borrow_mut();
            let refusal = |inner: &mut WindowInner| {
                finish_file_worker(inner);
                match inner.deferred_ui.take() {
                    Some(DeferredUiAction::MessageError { msg, .. }) => Some(msg),
                    Some(_) => panic!("expected an error message"),
                    None => None,
                }
            };
            // What the file code did to anything in this test, in order.
            let server_file = WidePath::from_str_lossless(r"\\server\share\a.txt");
            let actions = || -> Vec<(&str, WidePath)> {
                let log = crate::shell::file_ops::ACTION_LOG.lock().unwrap();
                log.iter()
                    .filter(|(_, p)| p.is_same_or_descendant_of(&work_wp) || *p == server_file)
                    .cloned()
                    .collect()
            };
            let new_folder = |name: &str| {
                let path = create_new_folder(&work_wp, name).unwrap();
                let identity = capture_file_identity(&path);
                UndoOp::NewFolder { path, identity }
            };
            inner.undo_stack.push(new_folder("older"));
            let file = create_new_text_file(&work_wp).unwrap();
            let file_disk = PathBuf::from(file.to_os_string());
            inner.undo_stack.push(UndoOp::NewFile {
                stamp: capture_file_stamp(&file),
                path: file,
                contents: None,
            });
            inner.undo_stack.push(new_folder("filled"));
            std::fs::write(&file_disk, b"edited").unwrap();
            std::fs::write(work.join("filled").join("mine.txt"), b"mine").unwrap();
            let identities = || {
                [
                    &file_disk,
                    &work.join("filled"),
                    &work.join("filled").join("mine.txt"),
                ]
                .map(|p| capture_file_identity(&WidePath::from_os_str(p.as_os_str())).unwrap())
            };
            let identities_before = identities();

            // Permanent refusals are shown once and leave the history. Nothing is deleted.
            inner.perform_undo();
            assert!(refusal(&mut inner).is_some_and(|m| m.contains("no longer empty")));
            assert_eq!(inner.undo_stack.undo_len(), 2);
            inner.perform_undo();
            assert!(refusal(&mut inner).is_some_and(|m| m.contains("was changed")));
            assert_eq!(inner.undo_stack.undo_len(), 1);
            assert_eq!(inner.undo_stack.redo_len(), 0);
            assert_eq!(actions(), [], "a refused step must not do anything");
            assert_eq!(std::fs::read(&file_disk).unwrap(), b"edited");
            assert_eq!(
                std::fs::read(work.join("filled").join("mine.txt")).unwrap(),
                b"mine"
            );
            assert_eq!(identities(), identities_before);

            // So are a folder that was replaced, and a file that has no Recycle Bin to go to.
            inner.undo_stack.push(new_folder("swapped"));
            std::fs::rename(work.join("swapped"), work.join("original")).unwrap();
            let swapped = create_new_folder(&work_wp, "swapped").unwrap();
            let swapped_id = capture_file_identity(&swapped);
            inner.perform_undo();
            assert!(refusal(&mut inner).is_some_and(|m| m.contains("was replaced")));
            assert_eq!(capture_file_identity(&swapped), swapped_id);
            inner.undo_stack.push(UndoOp::NewFile {
                path: server_file.clone(),
                stamp: None,
                contents: None,
            });
            inner.perform_undo();
            assert!(refusal(&mut inner).is_some_and(|m| m.contains("moved to the Recycle Bin")));
            assert_eq!(inner.undo_stack.undo_len(), 1);
            assert_eq!(actions(), [], "a refused step must not do anything");

            // A temporary refusal keeps the step, and it works once the folder is free.
            let in_use = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .custom_flags(0x0200_0000) // FILE_FLAG_BACKUP_SEMANTICS
                .open(work.join("older"))
                .unwrap();
            inner.perform_undo();
            assert!(refusal(&mut inner).is_some());
            assert_eq!(inner.undo_stack.undo_len(), 1);
            assert_eq!(actions(), [], "a refused step must not do anything");
            assert!(work.join("older").is_dir());
            drop(in_use);
            inner.perform_undo();
            assert_eq!(refusal(&mut inner), None);
            assert!(!work.join("older").exists());

            // Redo creates the folder again, and undo then accepts the new folder.
            inner.perform_redo();
            assert_eq!(refusal(&mut inner), None);
            assert!(work.join("older").is_dir());
            inner.perform_undo();
            assert_eq!(refusal(&mut inner), None);
            assert!(!work.join("older").exists());

            let older = WidePath::from_os_str(work.join("older").as_os_str());
            let done = [("remove folder", older.clone()), ("remove folder", older)];
            assert_eq!(actions(), done);

            // Redoing a delete where nothing can be recycled is refused and dropped.
            inner.undo_stack.push_redo(UndoOp::Recycle {
                pairs: vec![(
                    WidePath::from_str_lossless(r"\\server\share\a.txt"),
                    WidePath::from_slice(&[]),
                )],
                identities: Vec::new(),
            });
            inner.perform_redo();
            assert!(refusal(&mut inner).is_some_and(|m| m.contains("not repeated")));
            assert_eq!(
                inner.undo_stack.redo_len(),
                1,
                "only the older redo step is left"
            );
            assert_eq!(actions(), done, "a refused step must not do anything");
            assert_eq!(std::fs::read(&file_disk).unwrap(), b"edited");
            assert_eq!(identities(), identities_before);
        }
        let jobs = Rc::clone(&app.state.borrow().jobs);
        jobs.shutdown();
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(app.hwnd());
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Controls notify the window from inside calls that are made while the state is borrowed.
    #[test]
    fn notifications_from_our_own_control_calls_do_not_panic() {
        let root = std::env::temp_dir().join(format!(
            "lc-reentry-window-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        std::fs::create_dir(&root).unwrap();
        let app = AppWindow::create_and_show(LaunchOptions {
            initial_location: Some(Location::FsPath(WidePath::from_os_str(root.as_os_str()))),
            select_entry: None,
            limits: crate::model::entry::StorageLimits::default(),
            fake_mode: None,
            bench_actions: Vec::new(),
            bench_exit_after_settled_ms: None,
            metrics: None,
            settings_override: Some(root.join("settings.json")),
            theme_override: Some(ThemeKind::Light),
            size_override: Some((900, 600)),
            relaunch_tabs: RelaunchTabs::default(),
            shell_integrations: false,
        })
        .unwrap();
        let hwnd = app.hwnd();
        // Called directly, because main_wnd_proc would hide a panic.
        let typed = || unsafe {
            let wparam = WPARAM(IDC_EDIT_FILTER | (EN_CHANGE as usize) << 16);
            wnd_proc_inner(hwnd, WM_COMMAND, wparam, LPARAM(0));
            KillTimer(Some(hwnd), IDT_FILTER_DEBOUNCE).is_ok()
        };
        assert!(typed(), "typing starts the filter timer");

        let mut nmtv = NMTREEVIEWW {
            action: windows::Win32::UI::Controls::TVE_EXPAND,
            ..Default::default()
        };
        nmtv.hdr.idFrom = IDC_TREEVIEW;
        {
            let mut inner = app.state.borrow_mut();
            inner.deferred_ui = Some(DeferredUiAction::ShowChooseDetails);
            assert!(
                !typed(),
                "our own text change must not start the filter timer"
            );
            for code in [TVN_ITEMEXPANDINGW, TVN_ITEMEXPANDEDW, TVN_SELCHANGEDW] {
                nmtv.hdr.code = code;
                let lparam = LPARAM(&nmtv as *const _ as isize);
                unsafe { wnd_proc_inner(hwnd, WM_NOTIFY, WPARAM(IDC_TREEVIEW), lparam) };
            }
            assert!(
                inner.deferred_ui.take().is_some(),
                "a queued action must wait for the code that queued it"
            );

            // F6 moves the focus only after the state is released.
            inner.cycle_focus_region(true);
            assert!(inner.pending_sync.focus_target.take().is_some());

            // A failed sort or filter ends the wait, but only for the request it belongs to.
            let (tab_id, nav_gen, rev) = {
                let tab = inner.active_tab();
                (tab.tab_id, tab.nav_gen, tab.view_rev)
            };
            inner.proj_pending = true;
            inner.handle_projection_failed(tab_id, nav_gen, rev + 1);
            assert!(inner.proj_pending);
            inner.handle_projection_failed(tab_id, nav_gen, rev);
            assert!(!inner.proj_pending);
            assert!(inner.status_banner_notice.is_some());
        }
        let jobs = Rc::clone(&app.state.borrow().jobs);
        jobs.shutdown();
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn keyboard_moves_on_the_toolbar_are_spoken_once_and_without_a_borrow() {
        let t = RefreshTestApp::new("toolbar-speech", 1);
        let spoken = Rc::new(RefCell::new(Vec::new()));
        let state = Rc::clone(&t.app.state);
        let log = Rc::clone(&spoken);
        let _listening = crate::ui::accessibility::testing::listen(move |hwnd, text| {
            // A screen reader may call the window procedure from here.
            let inner = state.try_borrow_mut().expect("the state is still borrowed");
            assert_eq!(hwnd, inner.hwnd);
            log.borrow_mut().push(text);
        });

        // F6 until the toolbar has the focus.
        for _ in 0..5 {
            t.app.state.borrow_mut().cycle_focus_region(true);
            flush_win_sync(&t.app.state);
            if t.app.state.borrow().focused_chrome_idx.is_some() {
                break;
            }
        }
        let name = |idx: usize| {
            format_chrome_button_accessible_name(&t.app.state.borrow().chrome.buttons[idx])
        };
        assert_eq!(spoken.take(), [name(0)]);

        assert!(t.app.handle_chrome_focus_key(VK_END.0));
        let last = t.app.state.borrow().focused_chrome_idx.unwrap();
        assert_eq!(spoken.take(), [name(last)]);
        assert_eq!(name(last), "More options (Alt+M)");
        assert!(t.app.handle_chrome_focus_key(VK_END.0));
        assert!(spoken.take().is_empty(), "the focus did not move");
        assert!(t.app.handle_chrome_focus_key(VK_LEFT.0));
        assert_eq!(spoken.take(), ["View options, menu"]);

        // The mouse does not speak.
        let rect = t.app.state.borrow().chrome.buttons[last].rect;
        let at = LPARAM((rect.left + 4) as isize | ((rect.top + 4) as isize) << 16);
        unsafe { wnd_proc_inner(t.app.hwnd(), WM_MOUSEMOVE, WPARAM(0), at) };
        assert!(spoken.take().is_empty());
    }

    /// A real window on a folder of its own, whose messages are handled by `pump_until`.
    struct RefreshTestApp {
        app: AppWindow,
        root: PathBuf,
        work: PathBuf,
    }

    impl RefreshTestApp {
        fn new(tag: &str, files: usize) -> Self {
            let root = std::env::temp_dir().join(format!(
                "lc-{tag}-{}-{}",
                std::process::id(),
                crate::metrics::qpc_now()
            ));
            let work = root.join("work");
            std::fs::create_dir_all(&work).unwrap();
            for i in 0..files {
                std::fs::write(work.join(format!("item_{i:04}.txt")), b"x").unwrap();
            }
            let app = AppWindow::create_and_show(LaunchOptions {
                initial_location: Some(Location::FsPath(WidePath::from_os_str(work.as_os_str()))),
                select_entry: None,
                limits: crate::model::entry::StorageLimits::default(),
                fake_mode: None,
                bench_actions: Vec::new(),
                bench_exit_after_settled_ms: None,
                metrics: None,
                settings_override: Some(root.join("settings.json")),
                theme_override: Some(ThemeKind::Light),
                size_override: Some((900, 600)),
                relaunch_tabs: RelaunchTabs::default(),
                shell_integrations: false,
            })
            .unwrap();
            let me = Self { app, root, work };
            me.pump_until("the first load", |inner| {
                let view = inner.active_tab().committed.as_ref();
                view.is_some_and(|v| !v.is_streaming && v.ordered_indices.len() == files)
                    && !inner.proj_pending
                    && inner.pending_sync.lv_sync.is_none()
            });
            me
        }

        /// Handles window messages until `done`, and checks `done` after each of them. One message
        /// can deliver several results of the workers, so a state between two of them may never be
        /// seen here. To act in such a state, use `handle_results_until`.
        fn pump_until(&self, what: &str, mut done: impl FnMut(&mut WindowInner) -> bool) {
            use windows::Win32::UI::WindowsAndMessaging::{
                DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
            };
            // Only ends a hang. On a busy machine a refresh alone may wait REFRESH_WAIT_MAX.
            let deadline = Instant::now() + 3 * REFRESH_WAIT_MAX;
            loop {
                if done(&mut self.app.state.borrow_mut()) {
                    return;
                }
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                let mut msg = MSG::default();
                if unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                    unsafe { DispatchMessageW(&msg) };
                } else {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }

        /// Handles the results of the workers one at a time until `done`, and no window messages.
        fn handle_results_until(
            &self,
            what: &str,
            inner: &mut WindowInner,
            done: impl Fn(&WindowInner) -> bool,
        ) {
            let deadline = Instant::now() + 3 * REFRESH_WAIT_MAX;
            while !done(inner) {
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                match inner.jobs.try_recv() {
                    Some(event) => inner.handle_job_event(event),
                    None => std::thread::sleep(Duration::from_millis(1)),
                }
            }
        }

        fn work_path(&self) -> WidePath {
            WidePath::from_os_str(self.work.as_os_str())
        }

        /// Selects rows by name, as a click would leave them in both the model and the control.
        fn select(&self, names: &[&str]) {
            {
                let mut inner = self.app.state.borrow_mut();
                let idx = inner.active_tab;
                let view = inner.tabs[idx].committed.as_mut().unwrap();
                view.selected_keys = names.iter().copied().map(key).collect();
                view.focused_key = names.first().copied().map(key);
                view.top_anchor_key = None;
                inner.sync_active_view_to_listview(true, false);
            }
            flush_win_sync(&self.app.state);
        }
    }

    impl Drop for RefreshTestApp {
        fn drop(&mut self) {
            let jobs = Rc::clone(&self.app.state.borrow().jobs);
            jobs.shutdown();
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.app.hwnd());
            }
            // Settings that are still being written would bring the folder back.
            let saver = self.app.state.borrow().settings_saver.clone();
            if let Some(saver) = saver {
                let _ = saver.flush(Duration::from_secs(5));
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// Keeps every path lookup on the drive of the test folder waiting until the result is dropped.
    fn hold_disk(t: &RefreshTestApp) -> Vec<std::sync::mpsc::Sender<()>> {
        let probes = t.app.state.borrow().jobs.path_probes();
        crate::jobs::hold_lookups(&probes, &t.work_path())
    }

    fn work_link(t: &RefreshTestApp, target: &std::path::Path) -> String {
        let target = WidePath::from_os_str(target.as_os_str());
        let link = create_shortcut_lnk(&target, &t.work_path()).unwrap();
        String::from_utf16_lossy(link.file_name_u16())
    }

    /// Two shortcuts, to a folder and to a file, in the folder that is shown.
    fn app_with_links(tag: &str) -> (RefreshTestApp, String, String) {
        let t = RefreshTestApp::new(tag, 2);
        std::fs::create_dir(t.root.join("target")).unwrap();
        let to_folder = work_link(&t, &t.root.join("target"));
        let to_file = work_link(&t, &t.work.join("item_0000.txt"));
        t.app.state.borrow_mut().start_in_place_refresh(0, true);
        t.pump_until("the shortcuts", |inner| {
            let view = inner.active_tab().committed.as_ref().unwrap();
            view.ordered_indices.len() == 4 && inner.refresh.is_none() && !inner.proj_pending
        });
        (t, to_folder, to_file)
    }

    /// Shows an archive with three text files, each of which contains its own name.
    fn app_with_archive(tag: &str) -> RefreshTestApp {
        use std::io::Write;
        let t = RefreshTestApp::new(tag, 1);
        let path = t.root.join("a.zip");
        let mut zw = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for name in ["a.txt", "b.txt", "c.txt"] {
            zw.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zw.write_all(name.as_bytes()).unwrap();
        }
        zw.finish().unwrap();
        t.app.state.borrow_mut().start_navigation(
            0,
            Location::Archive {
                archive: WidePath::from_os_str(path.as_os_str()),
                inner: String::new(),
            },
            None,
            None,
        );
        flush_win_sync(&t.app.state);
        t.pump_until("the archive", |inner| {
            let view = inner.active_tab().committed.as_ref();
            view.is_some_and(|v| !v.is_streaming && v.ordered_indices.len() == 3)
                && !inner.proj_pending
                && inner.pending_sync.lv_sync.is_none()
        });
        t.select(&["a.txt"]);
        t
    }

    fn pump_until_shown(t: &RefreshTestApp, text: &str) {
        t.pump_until(text, |inner| {
            let shown = inner.quicklook.as_ref().and_then(|ql| ql.shown_text());
            shown.is_some_and(|shown| shown.contains(text))
        });
    }

    /// Takes the next answer of the archive preview worker without handling it.
    fn take_preview(inner: &mut WindowInner) -> JobEvent {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match inner.jobs.try_recv() {
                Some(ev @ JobEvent::ArchiveTempExtracted { .. }) => return ev,
                Some(ev) => inner.handle_job_event(ev),
                None => std::thread::sleep(Duration::from_millis(1)),
            }
            assert!(Instant::now() < deadline, "no preview arrived");
        }
    }

    fn queued_preview(inner: &WindowInner) -> Option<String> {
        match &inner.deferred_ui {
            Some(DeferredUiAction::OpenQuickLook { target, .. }) => Some(target.display_name()),
            _ => None,
        }
    }

    #[test]
    fn stepping_through_an_archive_previews_the_focused_item() {
        let t = app_with_archive("ql-step");
        t.app.state.borrow_mut().toggle_quicklook();
        pump_until_shown(&t, "a.txt");
        send(&t, WM_APP_QUICKLOOK_STEP, 1);
        pump_until_shown(&t, "b.txt");

        // Two steps before any result is handled: only the last one is shown.
        send(&t, WM_APP_QUICKLOOK_STEP, 1);
        send(&t, WM_APP_QUICKLOOK_STEP, 0);
        assert!(
            !t.app
                .state
                .borrow()
                .quicklook
                .as_ref()
                .unwrap()
                .shown_text()
                .is_some()
        );
        pump_until_shown(&t, "b.txt");

        let mut inner = t.app.state.borrow_mut();
        inner.step_quicklook(1);
        let late = take_preview(&mut inner);
        inner.step_quicklook(-1);
        inner.handle_job_event(late);
        assert_eq!(inner.quicklook.as_ref().unwrap().shown_text(), None);

        // An error is shown in the open preview, not in a dialog for every step.
        let mut error = take_preview(&mut inner);
        if let JobEvent::ArchiveTempExtracted { result, .. } = &mut error {
            *result = Err(ArchiveError::Other("too large".to_string()));
        }
        inner.handle_job_event(error);
        assert!(inner.deferred_ui.is_none());
        let shown = inner.quicklook.as_ref().unwrap().shown_text();
        assert!(shown.is_some_and(|s| s.contains("too large")));
        inner.close_quicklook();
        drop(inner);
        flush_win_sync(&t.app.state);
    }

    #[test]
    fn a_late_archive_preview_neither_opens_nor_asks_for_anything() {
        type Leave = fn(&mut WindowInner, Location);
        let ways: [(&str, Leave); 4] = [
            ("closed", |inner, _| inner.toggle_quicklook()),
            ("other tab", |inner, folder| {
                inner.open_tab(folder, true);
            }),
            ("tab closed", |inner, folder| {
                inner.open_tab(folder, false);
                inner.close_tab(0);
            }),
            ("left the archive", |inner, folder| {
                inner.start_navigation(0, folder, None, None);
            }),
        ];
        for (way, leave) in ways {
            for answered_first in [false, true] {
                let t = app_with_archive("ql-late");
                // Not This PC: a read of it that is cut short here can hang in a drive's driver.
                let folder = Location::FsPath(t.work_path());
                let mut inner = t.app.state.borrow_mut();
                inner.toggle_quicklook();
                let answer = take_preview(&mut inner);
                if answered_first {
                    inner.handle_job_event(answer);
                    assert_eq!(queued_preview(&inner).as_deref(), Some("a.txt"));
                    leave(&mut inner, folder);
                } else {
                    leave(&mut inner, folder);
                    inner.handle_job_event(answer);
                }
                assert_eq!(queued_preview(&inner), None, "{way}, {answered_first}");
                assert!(inner.quicklook.is_none(), "{way}");
                assert!(!inner.jobs.archive_preview_pending(), "{way}");
            }
        }

        // A question for a password that nobody needs any more is not asked. If it were, this
        // test would wait in the dialog.
        let t = app_with_archive("ql-late-pw");
        {
            let mut inner = t.app.state.borrow_mut();
            inner.toggle_quicklook();
            let mut answer = take_preview(&mut inner);
            if let JobEvent::ArchiveTempExtracted { result, .. } = &mut answer {
                *result = Err(ArchiveError::PasswordRequired);
            }
            inner.handle_job_event(answer);
            assert!(matches!(
                inner.deferred_ui,
                Some(DeferredUiAction::ArchivePasswordPrompt { .. })
            ));
            inner.close_quicklook();
        }
        drain_deferred_ui(&t.app.state);
    }

    #[test]
    fn a_preview_that_is_on_its_way_follows_the_selection() {
        let t = app_with_archive("ql-follow");
        for handled_first in [false, true] {
            t.select(&["a.txt"]);
            let mut inner = t.app.state.borrow_mut();
            inner.toggle_quicklook();
            let mut answer = Some(take_preview(&mut inner));
            if handled_first && let Some(answer) = answer.take() {
                inner.handle_job_event(answer);
                assert_eq!(queued_preview(&inner).as_deref(), Some("a.txt"));
            }
            let view = inner.tabs[0].committed.as_mut().unwrap();
            view.focused_key = Some(key("c.txt"));
            inner.update_quicklook_for_focused();
            if let Some(late) = answer {
                inner.handle_job_event(late);
            }
            assert_eq!(queued_preview(&inner), None);
            let next = take_preview(&mut inner);
            inner.handle_job_event(next);
            assert_eq!(queued_preview(&inner).as_deref(), Some("c.txt"));
            inner.close_quicklook();
            assert_eq!(queued_preview(&inner), None);
        }
    }

    #[test]
    fn a_new_active_tab_closes_quick_look() {
        type Open = fn(&mut WindowInner, WidePath);
        let ways: [(&str, Open); 3] = [
            ("reopened", |inner, _| inner.reopen_closed_tab()),
            ("duplicated", |inner, _| inner.duplicate_active_tab()),
            ("revealed", |inner, folder| {
                inner.reveal_transfer_targets(folder, vec![key("item_0000.txt")])
            }),
        ];
        for (way, open) in ways {
            let t = app_with_archive("ql-new-tab");
            let folder = t.work_path();
            {
                let mut inner = t.app.state.borrow_mut();
                inner.open_tab(Location::FsPath(folder.clone()), false);
                inner.close_tab(1);
                inner.toggle_quicklook();
            }
            pump_until_shown(&t, "a.txt");
            let mut inner = t.app.state.borrow_mut();
            // Now it says "Loading" for the next item.
            inner.step_quicklook(1);
            open(&mut inner, folder);
            assert_eq!((inner.tabs.len(), inner.active_tab), (2, 1), "{way}");
            assert!(inner.quicklook.is_none(), "{way}");
            assert!(!inner.jobs.archive_preview_pending(), "{way}");
            drop(inner);
            flush_win_sync(&t.app.state);
        }
    }

    #[test]
    fn a_password_entered_in_the_meantime_is_used_without_asking_again() {
        let t = app_with_archive("ql-known-pw");
        {
            let mut inner = t.app.state.borrow_mut();
            inner.toggle_quicklook();
            let mut answer = take_preview(&mut inner);
            let JobEvent::ArchiveTempExtracted {
                archive, result, ..
            } = &mut answer
            else {
                unreachable!()
            };
            let archive = archive.clone();
            *result = Err(ArchiveError::PasswordRequired);
            inner.handle_job_event(answer);
            let name = archive.to_string_lossy().to_lowercase();
            inner.archive_passwords.insert(name.clone(), String::new());
            assert_eq!(inner.password_entered_since(&archive, false), None);
            inner.archive_passwords.insert(name, "known".to_string());
            assert_eq!(inner.password_entered_since(&archive, true), None);
        }
        // If it asked, this test would wait in the dialog.
        drain_deferred_ui(&t.app.state);
        let mut inner = t.app.state.borrow_mut();
        assert!(inner.jobs.archive_preview_pending());
        let answer = take_preview(&mut inner);
        inner.handle_job_event(answer);
        assert_eq!(queued_preview(&inner).as_deref(), Some("a.txt"));
        inner.close_quicklook();
    }

    #[test]
    fn commands_do_not_act_on_a_focused_item_that_the_filter_hides() {
        let t = RefreshTestApp::new("hidden-focus", 3);
        t.select(&["item_0000.txt"]);
        t.app
            .state
            .borrow_mut()
            .apply_filter_text("0002".to_string());
        t.pump_until("the filter", |inner| {
            let view = inner.active_tab().committed.as_ref().unwrap();
            view.ordered_indices.len() == 1 && !inner.proj_pending
        });
        let mut inner = t.app.state.borrow_mut();
        let view = inner.tabs[0].committed.as_mut().unwrap();
        view.focused_key = Some(key("item_0000.txt"));
        assert!(inner.focused_row_target().is_none());
        inner.execute_command(Command::OpenFocused);
        assert!(inner.deferred_ui.is_none());
        let view = inner.tabs[0].committed.as_mut().unwrap();
        view.focused_key = Some(key("item_0002.txt"));
        let shown = inner.focused_row_target().map(|(_, p)| p.display_name());
        assert_eq!(shown.as_deref(), Some("item_0002.txt"));
    }

    fn no_lookup(inner: &WindowInner) -> bool {
        inner.pending_probes.is_empty()
    }

    #[test]
    fn shortcuts_open_as_before_once_their_target_is_known() {
        let (t, to_folder, to_file) = app_with_links("link-open");
        let target = t.root.join("target").to_string_lossy().to_lowercase();
        let is_target = |tab: &TabState| {
            tab.visible_location()
                .as_fs_path()
                .is_some_and(|p| p.to_string_lossy().to_lowercase() == target)
        };

        t.select(&[&to_file]);
        {
            let mut inner = t.app.state.borrow_mut();
            inner.execute_command(Command::OpenFocused);
            t.handle_results_until("the file", &mut inner, no_lookup);
            // Taken before it can start anything.
            assert!(matches!(
                inner.deferred_ui.take(),
                Some(DeferredUiAction::OpenFileViaShell(p)) if p.to_string_lossy().ends_with(&to_file)
            ));

            // The menu offers this for every shortcut, but nothing else is started by it.
            inner.execute_command(Command::OpenFocusedFolderInNewTab);
            t.handle_results_until("no folder", &mut inner, no_lookup);
            assert!(inner.deferred_ui.is_none());
            assert_eq!(inner.tabs.len(), 1);
            assert!(inner.status_banner_notice.take().is_some());
        }

        t.select(&[&to_folder]);
        let mut inner = t.app.state.borrow_mut();
        inner.execute_command(Command::OpenFocusedFolderInNewTab);
        t.handle_results_until("the new tab", &mut inner, no_lookup);
        assert_eq!((inner.tabs.len(), inner.active_tab), (2, 0));
        assert!(is_target(&inner.tabs[1]));
        inner.execute_command(Command::OpenFocused);
        t.handle_results_until("the folder", &mut inner, no_lookup);
        assert!(is_target(&inner.tabs[0]));
        assert!(inner.deferred_ui.is_none());
    }

    #[test]
    fn a_menu_for_a_shortcut_opens_while_its_target_hangs() {
        let (t, _, to_file) = app_with_links("link-menu");
        t.select(&[&to_file]);
        let _held = hold_disk(&t);
        let mut inner = t.app.state.borrow_mut();
        inner.prepare_list_context_menu(POINT::default());
        let Some(DeferredUiAction::PopupMenu { items, .. }) = inner.deferred_ui.take() else {
            panic!("no menu");
        };
        for id in [IDM_CMD_OPEN, IDM_CMD_OPEN_TAB, IDM_CMD_OPEN_WIN] {
            let offered = |e: &PopupMenuEntry| matches!(e, PopupMenuEntry::Item(i) if i.id == id);
            assert!(items.iter().any(offered), "{id}");
        }
        assert!(no_lookup(&inner));
    }

    #[test]
    fn a_late_answer_about_a_shortcut_does_nothing_after_the_user_moved_on() {
        let (t, to_folder, to_file) = app_with_links("link-late");
        open_other_tab(&t, 1);
        type MoveOn = fn(&mut WindowInner);
        let ways: [(&str, MoveOn); 4] = [
            ("Esc", |inner| inner.execute_command(Command::CancelPending)),
            ("another tab", |inner| inner.switch_to_tab(1)),
            ("a dialog", |inner| inner.in_modal_prompt = true),
            ("another item", |inner| {
                let idx = inner.active_tab;
                let view = inner.tabs[idx].committed.as_mut().unwrap();
                view.focused_key = Some(key("item_0001.txt"));
            }),
        ];
        for link in [&to_folder, &to_file] {
            for (way, move_on) in ways {
                t.app.state.borrow_mut().switch_to_tab(0);
                flush_win_sync(&t.app.state);
                t.pump_until("the first tab", |inner| {
                    inner.active_tab().pending.is_none() && inner.refresh.is_none()
                });
                t.select(&[link]);
                let held = hold_disk(&t);
                let mut inner = t.app.state.borrow_mut();
                let shown = inner.tabs[0].visible_location().clone();
                inner.execute_command(Command::OpenFocused);
                assert!(inner.is_opening_shortcut(), "{way}");
                move_on(&mut inner);
                assert!(!inner.is_opening_shortcut() || way == "a dialog" || way == "another item");
                drop(held);
                t.handle_results_until("the answer", &mut inner, no_lookup);
                assert!(inner.deferred_ui.is_none(), "{way}");
                assert_eq!(*inner.tabs[0].visible_location(), shown, "{way}");
                assert_eq!(inner.tabs.len(), 2);
                inner.in_modal_prompt = false;
            }
        }
    }

    #[test]
    fn reopening_a_tab_does_not_wait_for_the_disk() {
        let t = RefreshTestApp::new("reopen", 2);
        let gone = t.root.join("gone");
        std::fs::create_dir(&gone).unwrap();
        let gone_wp = WidePath::from_os_str(gone.as_os_str());
        let close_gone_tab = || {
            let mut inner = t.app.state.borrow_mut();
            inner.closed_tabs.push_back(ClosedTabRecord {
                location: Location::FsPath(gone_wp.clone()),
                sort: SortSpec::default(),
                filter_text: "x".into(),
                show_hidden: false,
                focused_key: None,
            });
        };
        let is_at = |tab: &TabState, path: &std::path::Path| {
            tab.visible_location().as_fs_path() == Some(&WidePath::from_os_str(path.as_os_str()))
        };

        close_gone_tab();
        t.app.state.borrow_mut().reopen_closed_tab();
        t.pump_until("the folder", |inner| inner.active_tab().committed.is_some());
        {
            let mut inner = t.app.state.borrow_mut();
            assert!(is_at(inner.active_tab(), &gone));
            assert_eq!(inner.active_tab().saved_filter, "x");
            inner.close_tab(1);
            inner.closed_tabs.clear();
        }
        std::fs::remove_dir(&gone).unwrap();

        // A missing folder still leads to the nearest one that is left, without its filter.
        close_gone_tab();
        t.app.state.borrow_mut().reopen_closed_tab();
        t.pump_until("the parent", |inner| {
            inner.active_tab().committed.is_some() && is_at(inner.active_tab(), &t.root)
        });
        {
            let mut inner = t.app.state.borrow_mut();
            let notice = inner.status_banner_notice.take();
            assert!(notice.is_some_and(|n| n.contains("Original folder missing")));
            assert_eq!(inner.active_tab().saved_filter, "");
            inner.close_tab(1);
            inner.closed_tabs.clear();
        }

        // An answer that comes after the user went elsewhere in that tab changes nothing.
        let held = hold_disk(&t);
        close_gone_tab();
        t.app.state.borrow_mut().reopen_closed_tab();
        t.pump_until("the error", |inner| inner.active_tab().error.is_some());
        let mut inner = t.app.state.borrow_mut();
        assert_eq!(inner.pending_probes.len(), 1);
        let active = inner.active_tab;
        inner.start_navigation(active, Location::FsPath(t.work_path()), None, None);
        drop(held);
        t.handle_results_until("the other folder", &mut inner, |inner| {
            inner.active_tab().committed.is_some()
        });
        assert!(is_at(inner.active_tab(), &t.work));
        assert!(inner.status_banner_notice.is_none());
    }

    fn send(t: &RefreshTestApp, msg: u32, wparam: usize) -> isize {
        unsafe { SendMessageW(t.app.hwnd(), msg, Some(WPARAM(wparam)), Some(LPARAM(0))) }.0
    }

    fn saved_settings(t: &RefreshTestApp) -> Settings {
        load_settings(Some(t.root.join("settings.json"))).settings
    }

    fn open_top_and_reopen_tabs(t: &RefreshTestApp, reopen: bool) -> Vec<String> {
        let mut inner = t.app.state.borrow_mut();
        inner.settings.reopen_previous_tabs = reopen;
        inner.open_tab(
            Location::FsPath(WidePath::from_os_str(t.root.as_os_str())),
            false,
        );
        [&t.work, &t.root]
            .map(|p| p.to_string_lossy().into_owned())
            .to_vec()
    }

    #[test]
    fn session_end_saves_tabs_and_placement() {
        let t = RefreshTestApp::new("session-end", 2);
        let tabs = open_top_and_reopen_tabs(&t, true);

        assert_eq!(send(&t, WM_QUERYENDSESSION, 0), 1);
        send(&t, WM_ENDSESSION, 0);
        assert!(!t.root.join("settings.json").exists());
        t.pump_until("the other tab", |inner| inner.tabs[1].committed.is_some());

        send(&t, WM_ENDSESSION, 1);
        let saved = saved_settings(&t);
        assert_eq!(saved.last_session_tabs, tabs);
        assert_ne!(saved.placement.x, i32::MIN);
    }

    fn shutdown_block_reason(t: &RefreshTestApp) -> Option<String> {
        use windows::Win32::System::Shutdown::ShutdownBlockReasonQuery;
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        unsafe { ShutdownBlockReasonQuery(t.app.hwnd(), Some(PWSTR(buf.as_mut_ptr())), &mut len) }
            .ok()
            .map(|()| String::from_utf16_lossy(&buf[..buf.iter().position(|c| *c == 0).unwrap()]))
    }

    #[test]
    fn running_file_operation_blocks_the_session_end() {
        let t = RefreshTestApp::new("session-busy", 1);
        let dest = t.root.join("dest");
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(dest.join("item_0000.txt"), b"old").unwrap();
        // Waits for an answer about the name, which this test never gives.
        let ops = t.app.state.borrow_mut().ensure_ops_sta();
        ops.submit(
            WriteVerb::Copy,
            vec![WidePath::from_os_str(
                t.work.join("item_0000.txt").as_os_str(),
            )],
            Some(WidePath::from_os_str(dest.as_os_str())),
            false,
            t.app.hwnd(),
        )
        .unwrap();

        for _ in 0..2 {
            assert_eq!(send(&t, WM_QUERYENDSESSION, 0), 0);
            assert!(shutdown_block_reason(&t).is_some_and(|r| r.contains("file operation")));
            // The user kept Windows running.
            send(&t, WM_ENDSESSION, 0);
            assert_eq!(shutdown_block_reason(&t), None);
            assert!(ops.is_busy());
        }

        assert_eq!(send(&t, WM_QUERYENDSESSION, 0), 0);
        ops.request_cancel();
        let deadline = Instant::now() + Duration::from_secs(20);
        while ops.is_busy() {
            assert!(Instant::now() < deadline, "the copy did not stop");
            std::thread::sleep(Duration::from_millis(1));
        }
        // Its summary would open a dialog.
        assert!(ops.pop_result().is_some());
        send(&t, WM_APP_OPS_DONE, 0);
        assert_eq!(shutdown_block_reason(&t), None);
        assert_eq!(send(&t, WM_QUERYENDSESSION, 0), 1);
        assert_eq!(std::fs::read(dest.join("item_0000.txt")).unwrap(), b"old");
        ops.shutdown();
    }

    /// The stand-in for the new version only writes down its arguments.
    #[test]
    fn update_relaunch_passes_the_tabs_on_without_saving_them() {
        let t = RefreshTestApp::new("relaunch", 2);
        let tabs = open_top_and_reopen_tabs(&t, false);
        t.app.state.borrow_mut().switch_to_tab(1);
        let exe = t.root.join("new.cmd");
        std::fs::write(
            &exe,
            "@echo %*> \"%~dp0args.part\"\r\n@ren \"%~dp0args.part\" args.txt\r\n",
        )
        .unwrap();

        let events = Arc::clone(&t.app.state.borrow().install_events);
        events.lock().unwrap().push_back(Ok(exe));
        send(&t, WM_APP_UPDATE_INSTALLED, 0);

        let out = t.root.join("args.txt");
        let deadline = Instant::now() + Duration::from_secs(20);
        while !out.exists() {
            assert!(Instant::now() < deadline, "nothing was started");
            std::thread::sleep(Duration::from_millis(5));
        }
        let args = std::fs::read_to_string(&out).unwrap().replace('"', "");
        let settings = t.root.join("settings.json");
        assert_eq!(
            args.trim(),
            format!(
                "--relaunch --test-settings {} --relaunch-tab {} --relaunch-active-tab {}",
                settings.display(),
                tabs[0],
                tabs[1]
            )
        );
        let saved = saved_settings(&t);
        assert!(saved.last_session_tabs.is_empty());
        assert_ne!(saved.placement.x, i32::MIN);
    }

    #[test]
    fn relaunch_opens_the_tabs_even_if_a_folder_is_gone() {
        let root = std::env::temp_dir().join(format!(
            "lc-relaunch-tabs-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let tabs = [&root, &root.join("gone"), &work]
            .map(|p| Location::FsPath(WidePath::from_os_str(p.as_os_str())))
            .to_vec();
        let app = AppWindow::create_and_show(LaunchOptions {
            initial_location: None,
            select_entry: None,
            limits: crate::model::entry::StorageLimits::default(),
            fake_mode: None,
            bench_actions: Vec::new(),
            bench_exit_after_settled_ms: None,
            metrics: None,
            settings_override: Some(root.join("settings.json")),
            theme_override: Some(ThemeKind::Light),
            size_override: Some((900, 600)),
            relaunch_tabs: RelaunchTabs {
                tabs: tabs.clone(),
                active: 2,
            },
            shell_integrations: false,
        })
        .unwrap();
        let t = RefreshTestApp { app, root, work };
        t.pump_until("all tabs", |inner| {
            inner.tabs.iter().all(|tab| tab.pending.is_none())
        });
        let inner = t.app.state.borrow();
        let open: Vec<Location> = inner
            .tabs
            .iter()
            .map(|tab| tab.visible_location().clone())
            .collect();
        assert_eq!(open, tabs);
        assert_eq!(inner.active_tab, 2);
        assert!(inner.tabs[1].error.is_some());
        assert!(inner.tabs[0].committed.is_some() && inner.tabs[2].committed.is_some());
        drop(inner);
    }

    fn key(name: &str) -> EntryKey {
        EntryKey::from_slice(&name.encode_utf16().collect::<Vec<u16>>())
    }

    fn shown(inner: &WindowInner) -> &CommittedView {
        inner.active_tab().committed.as_ref().unwrap()
    }

    #[test]
    fn a_change_during_a_refresh_never_shows_a_partial_list_or_loses_the_selection() {
        let t = RefreshTestApp::new("refresh-partial", 12_000);
        let picked = ["item_0002.txt", "item_1500.txt", "item_11999.txt"];
        t.select(&picked);
        let want: HashSet<EntryKey> = picked.iter().copied().map(key).collect();
        let dir = t.work_path();
        std::fs::write(t.work.join("new_a.txt"), b"x").unwrap();
        t.app.state.borrow_mut().handle_watcher_dirty(&dir);
        let mut fewest = usize::MAX;
        let mut notices = 0;
        t.pump_until("both new files", |inner| {
            let view = shown(inner);
            let rows = view.ordered_indices.len();
            let settled = !view.is_streaming && inner.active_tab().pending.is_none();
            fewest = fewest.min(rows);
            // The second file comes once the folder is being read, or at the latest after that.
            let reading = inner
                .refresh
                .as_ref()
                .is_none_or(|r| !r.snapshot.entries.is_empty());
            if reading && notices == 0 {
                std::fs::write(t.work.join("new_b.txt"), b"x").unwrap();
            }
            if (reading || notices > 0) && notices < 5 {
                notices += 1;
                inner.handle_watcher_dirty(&dir);
            }
            rows == 12_002 && settled && !inner.proj_pending && inner.pending_sync.lv_sync.is_none()
        });
        assert_eq!(
            fewest, 12_000,
            "the old list must stay until the new one is ready"
        );
        let inner = t.app.state.borrow();
        assert_eq!(shown(&inner).selected_keys, want);
        assert_eq!(shown(&inner).focused_key, Some(key("item_0002.txt")));
        assert_eq!(
            unsafe { SendMessageW(inner.listview.hwnd, LVM_GETSELECTEDCOUNT, None, None) }.0,
            3
        );
    }

    #[test]
    fn a_worker_makes_the_key_index_and_the_window_does_without_it_until_then() {
        let t = RefreshTestApp::new("key-index", 300);
        t.pump_until("the index", |inner| shown(inner).snapshot.finds_keys_fast());
        let mut inner = t.app.state.borrow_mut();
        let idx = inner.active_tab;
        let mut view = make_test_view(&t.work_path().to_string_lossy(), 5_000, 3);
        view.focused_key = Some(key("item_4999.txt"));
        inner.tabs[idx].committed = Some(view);
        inner.sync_active_view_to_listview(true, false);
        inner.refresh_chrome_only();
        assert!(inner.active_eligibility(false).can_open);
        let status = crate::ui::chrome::format_status_bar(inner.active_tab());
        assert!(status.contains("3 selected (303 B)"), "{status}");
        assert!(!shown(&inner).snapshot.finds_keys_fast());
        shown(&inner).snapshot.build_key_index();
        assert_eq!(
            crate::ui::chrome::format_status_bar(inner.active_tab()),
            status
        );
    }

    /// What painting only `area` puts on a white window of this size.
    fn painted(inner: &WindowInner, area: RECT, w: i32, h: i32) -> Vec<u32> {
        use windows::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GetDIBits, PatBlt, WHITENESS,
        };
        unsafe {
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, w, h);
            let old = SelectObject(dc, HGDIOBJ(bitmap.0));
            let _ = PatBlt(dc, 0, 0, w, h, WHITENESS);
            inner.paint_chrome_buffered(dc, &area, w, h);
            let _ = SelectObject(dc, old);
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut pixels = vec![0u32; (w * h) as usize];
            let bits = Some(pixels.as_mut_ptr().cast());
            let lines = GetDIBits(dc, bitmap, 0, h as u32, bits, &mut info, DIB_RGB_COLORS);
            assert_eq!(lines, h);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
            pixels.iter().map(|p| p & 0xFF_FFFF).collect()
        }
    }

    #[test]
    fn commands_follow_the_selection_and_the_operations_that_run_now() {
        let t = RefreshTestApp::new("eligible", 200);
        std::fs::create_dir_all(t.root.join("dest")).unwrap();
        std::fs::write(t.root.join("dest/item_0007.txt"), b"other").unwrap();
        let mut inner = t.app.state.borrow_mut();
        // Delete, rename and copy to another folder, with these items selected.
        let can = |inner: &mut WindowInner, names: &[&str]| {
            let idx = inner.active_tab;
            let view = inner.tabs[idx].committed.as_mut().unwrap();
            view.selected_keys = names.iter().copied().map(key).collect();
            view.focused_key = names.last().copied().map(key);
            let e = inner.active_eligibility(false);
            (e.can_delete, e.can_rename, e.can_copy_to)
        };
        let (used, free) = ("item_0007.txt", "item_0008.txt");
        assert_eq!(can(&mut inner, &[used]), (true, true, true));
        during_a_copy(&t, &mut inner, r"work\item_0007.txt", "dest", |inner| {
            for _ in 0..2 {
                assert_eq!(can(inner, &[free]), (true, true, true));
                assert_eq!(can(inner, &[used]), (false, false, true));
                assert_eq!(can(inner, &[free, used]), (false, false, true));
            }
            // A second operation counts from the moment it is submitted.
            let second = vec![t.wide(r"work\item_0008.txt")];
            assert!(inner.dispatch_transfer(second, t.wide("dest"), true, None));
            assert_eq!(can(inner, &[free]), (false, false, false));
            assert_eq!(can(inner, &["item_0009.txt"]), (true, true, true));
            inner.ops_sta.as_ref().unwrap().request_cancel();
        });
        assert_eq!(can(&mut inner, &[free, used]), (true, false, true));
        assert_eq!(can(&mut inner, &[used]), (true, true, true));
    }

    #[test]
    fn hovering_repaints_only_the_bar_with_the_highlight() {
        let t = RefreshTestApp::new("hover", 3);
        t.select(&["item_0001.txt"]);
        let mut inner = t.app.state.borrow_mut();
        let (w, h) = (1100, 400);

        inner.compute_chrome_and_tips(w, h);
        let dpi = inner.dpi;
        inner.chrome.set_scroll_top(w, &dpi, true);
        inner.chrome.set_status_action(w, &dpi, Some("Show files"));
        let (top_end, status_start) = (inner.chrome.content_top, inner.chrome.status_top - 1);
        // The list, which is a window of its own, is not painted here.
        let part = |top, bottom| RECT {
            left: 0,
            top,
            right: w,
            bottom,
        };
        let full = part(0, h);
        inner.hover_target = None;
        let plain = painted(&inner, full, w, h);
        let mut targets: Vec<ChromeTarget> = Vec::new();
        for y in (0..top_end).chain(status_start..h).step_by(4) {
            for x in (0..w).step_by(4) {
                if let Some(target) = inner.chrome.hit_test(x, y)
                    && !targets.contains(&target)
                {
                    targets.push(target);
                }
            }
        }
        for wanted in [
            ChromeTarget::Tab(0),
            ChromeTarget::CmdNewFolder,
            ChromeTarget::StatusAction,
            ChromeTarget::ScrollToTop,
            ChromeTarget::StatusViewDetails,
            ChromeTarget::StatusViewThumbnails,
        ] {
            assert!(targets.contains(&wanted), "{wanted:?} in {targets:?}");
        }
        let mut visible = 0;
        for target in targets {
            inner.pending_sync = PendingWinSync::default();
            inner.set_hover_target(Some(target.clone()));
            let in_status = inner.pending_sync.repaint_status_bar;
            assert_ne!(in_status, inner.pending_sync.repaint_top_bars, "{target:?}");
            assert!(!inner.pending_sync.repaint_main);
            let bar = if in_status {
                part(status_start, h)
            } else {
                part(0, top_end)
            };
            let hovered = painted(&inner, full, w, h);
            let only_bar = painted(&inner, bar, w, h);
            for y in 0..h {
                let row = (y * w) as usize..((y + 1) * w) as usize;
                if (bar.top..bar.bottom).contains(&y) {
                    assert!(hovered[row.clone()] == only_bar[row], "{target:?} row {y}");
                } else {
                    assert!(
                        hovered[row.clone()] == plain[row.clone()],
                        "{target:?} row {y}"
                    );
                    assert!(
                        only_bar[row].iter().all(|&p| p == 0xFF_FFFF),
                        "{target:?} row {y}"
                    );
                }
            }
            visible += usize::from(hovered != plain);
            inner.set_hover_target(None);
            assert_eq!(inner.pending_sync.repaint_status_bar, in_status);
        }
        assert!(visible > 10, "{visible}");
        // From one bar to the other, both change.
        inner.set_hover_target(Some(ChromeTarget::StatusAction));
        inner.pending_sync = PendingWinSync::default();
        inner.set_hover_target(Some(ChromeTarget::NavUp));
        assert!(inner.pending_sync.repaint_status_bar && inner.pending_sync.repaint_top_bars);
    }

    fn refresh_is_over(inner: &WindowInner) -> bool {
        inner.refresh.is_none()
            && !inner.active_tab().last_dirty
            && inner.active_tab().pending.is_none()
            && !shown(inner).is_streaming
            && !inner.proj_pending
            && inner.pending_sync.lv_sync.is_none()
    }

    impl RefreshTestApp {
        /// Waits for the file worker and handles its results without window messages, so that no
        /// dialog opens. Returns the text of the error that the user would see.
        fn finish_ops(&self, inner: &mut WindowInner) -> Option<String> {
            finish_file_worker(inner);
            match inner.deferred_ui.take() {
                Some(DeferredUiAction::MessageError { msg, .. }) => Some(msg),
                Some(_) => panic!("expected an error message or nothing"),
                None => None,
            }
        }

        fn undo(&self, inner: &mut WindowInner) -> Option<String> {
            inner.perform_undo();
            self.finish_ops(inner)
        }

        fn redo(&self, inner: &mut WindowInner) -> Option<String> {
            inner.perform_redo();
            self.finish_ops(inner)
        }

        fn wide(&self, rel: &str) -> WidePath {
            WidePath::from_os_str(self.root.join(rel).as_os_str())
        }

        fn read(&self, rel: &str) -> Option<String> {
            std::fs::read_to_string(self.root.join(rel)).ok()
        }

        /// Records the creation of folder `older`, as the step below the one that is tested.
        fn push_older_step(&self, inner: &mut WindowInner) {
            let path = create_new_folder(&self.work_path(), "older").unwrap();
            let identity = capture_file_identity(&path);
            inner.undo_stack.push(UndoOp::NewFolder { path, identity });
        }

        /// Moves files that hold their own name from `work` to a new folder `dest`.
        fn move_to_dest(&self, inner: &mut WindowInner, names: &[&str]) {
            std::fs::create_dir(self.root.join("dest")).unwrap();
            let sources = names
                .iter()
                .map(|n| {
                    std::fs::write(self.work.join(n), n).unwrap();
                    self.wide(&format!("work/{n}").replace('/', "\\"))
                })
                .collect();
            assert!(inner.dispatch_transfer(sources, self.wide("dest"), true, None));
            assert_eq!(self.finish_ops(inner), None);
        }
    }

    #[test]
    fn bl067_undo_of_a_move_does_what_it_can_and_does_not_block_older_steps() {
        let t = RefreshTestApp::new("undo-partial", 0);
        let mut inner = t.app.state.borrow_mut();
        t.push_older_step(&mut inner);
        t.move_to_dest(&mut inner, &["a.txt", "b.txt", "c.txt"]);
        // "b" is gone and "c" is another file now.
        std::fs::remove_file(t.root.join("dest/b.txt")).unwrap();
        std::fs::rename(t.root.join("dest/c.txt"), t.root.join("dest/c_old.txt")).unwrap();
        std::fs::write(t.root.join("dest/c.txt"), "foreign").unwrap();

        let msg = t.undo(&mut inner).expect("the user must be told");
        assert!(msg.contains("b.txt") && msg.contains("c.txt"), "{msg}");
        assert_eq!(t.read("work/a.txt").as_deref(), Some("a.txt"));
        assert_eq!(t.read("dest/c.txt").as_deref(), Some("foreign"));
        assert_eq!(t.read("work/c.txt"), None);

        // Nothing is left of the step, so the older one is next.
        assert_eq!(t.undo(&mut inner), None);
        assert!(!t.work.join("older").exists());
        // Both can be redone, the move for the item that came back.
        assert_eq!(t.redo(&mut inner), None);
        assert!(t.work.join("older").is_dir());
        assert_eq!(t.redo(&mut inner), None);
        assert_eq!(t.read("dest/a.txt").as_deref(), Some("a.txt"));
        assert_eq!(t.read("dest/c.txt").as_deref(), Some("foreign"));
        assert_eq!(t.undo(&mut inner), None);
        assert_eq!(t.read("work/a.txt").as_deref(), Some("a.txt"));
    }

    #[test]
    fn bl067_a_taken_place_is_never_replaced_and_blocks_older_steps_only_once() {
        let t = RefreshTestApp::new("undo-taken", 0);
        let mut inner = t.app.state.borrow_mut();
        t.push_older_step(&mut inner);
        t.move_to_dest(&mut inner, &["a.txt"]);
        std::fs::write(t.work.join("a.txt"), "newer").unwrap();
        let msg = t.undo(&mut inner).unwrap();
        assert!(msg.contains("already exists"), "{msg}");
        assert_eq!(inner.undo_stack.undo_len(), 2, "it can be tried again");
        let msg = t.undo(&mut inner).unwrap();
        assert!(msg.contains("removed from the history"), "{msg}");
        assert_eq!(t.read("work/a.txt").as_deref(), Some("newer"));
        assert_eq!(t.read("dest/a.txt").as_deref(), Some("a.txt"));
        assert_eq!(t.undo(&mut inner), None);
        assert!(!t.work.join("older").exists());
    }

    #[test]
    fn bl067_undo_of_a_multi_rename_skips_replaced_items() {
        let t = RefreshTestApp::new("undo-batch", 0);
        let mut inner = t.app.state.borrow_mut();
        for n in ["a1", "b1"] {
            std::fs::write(t.work.join(n), n).unwrap();
        }
        let dir = t.work_path();
        inner.undo_stack.push(UndoOp::BatchRename {
            items: vec![("a".into(), "a1".into()), ("b".into(), "b1".into())],
            identities: ["a1", "b1"]
                .map(|n| capture_file_identity(&t.wide(&format!("work\\{n}"))))
                .to_vec(),
            dir,
        });
        std::fs::remove_file(t.work.join("b1")).unwrap();
        std::fs::write(t.work.join("b1"), "foreign").unwrap();
        std::fs::write(t.work.join("keeps the old file id busy"), "").unwrap();
        let msg = t.undo(&mut inner).expect("the user must be told");
        assert!(msg.contains("b1"), "{msg}");
        assert_eq!(t.read("work/a").as_deref(), Some("a1"));
        assert_eq!(t.read("work/b1").as_deref(), Some("foreign"));
        assert_eq!(inner.undo_stack.undo_len(), 0);
        assert_eq!(t.redo(&mut inner), None);
        assert_eq!(t.read("work/a1").as_deref(), Some("a1"));
    }

    #[test]
    fn bl067_a_rename_ended_with_tab_can_be_undone() {
        let t = RefreshTestApp::new("undo-tab", 2);
        t.select(&["item_0000.txt"]);
        let mut inner = t.app.state.borrow_mut();
        inner.begin_inline_rename();
        assert!(inner.inline_mode.is_some());
        set_window_text_str(inner.edit_inline, "renamed.txt");
        inner.commit_inline_rename_and_advance_inner(true);
        assert!(t.work.join("renamed.txt").exists());
        assert_eq!(inner.undo_stack.undo_len(), 1);
        inner.inline_mode = None;
        assert_eq!(t.undo(&mut inner), None);
        assert!(t.work.join("item_0000.txt").exists());
        assert!(!t.work.join("renamed.txt").exists());
    }

    #[test]
    fn bl067_the_next_step_waits_for_a_queued_one() {
        let t = RefreshTestApp::new("undo-queued", 0);
        let mut inner = t.app.state.borrow_mut();
        t.push_older_step(&mut inner);
        t.move_to_dest(&mut inner, &["a.txt"]);
        inner.perform_undo();
        // Its result is not handled yet, whether or not the worker is done.
        inner.perform_undo();
        assert_eq!(inner.undo_stack.undo_len(), 1);
        assert_eq!(inner.pending_op_meta.len(), 1);
        inner.perform_redo();
        assert!(t.work.join("older").is_dir());
        assert_eq!(inner.undo_stack.undo_len(), 1);
        assert_eq!(t.finish_ops(&mut inner), None);
        assert_eq!(t.read("work/a.txt").as_deref(), Some("a.txt"));
        assert_eq!(inner.undo_stack.redo_len(), 1);
        assert_eq!(t.undo(&mut inner), None);
        assert!(!t.work.join("older").exists());
    }

    /// Runs `check` while a copy into `dest` is held back at its name conflict, then ends it.
    fn during_a_copy(
        t: &RefreshTestApp,
        inner: &mut WindowInner,
        source: &str,
        dest: &str,
        check: impl FnOnce(&mut WindowInner),
    ) {
        assert!(inner.dispatch_transfer(vec![t.wide(source)], t.wide(dest), false, None));
        let ctrl = inner.ops_sta.as_ref().unwrap().active_transfer().unwrap();
        let deadline = Instant::now() + 3 * REFRESH_WAIT_MAX;
        while ctrl.take_pending_conflict().is_none() {
            assert!(Instant::now() < deadline, "no conflict question");
            std::thread::sleep(Duration::from_millis(1));
        }
        check(inner);
        ctrl.request_cancel();
        while inner.ops_is_busy() {
            std::thread::sleep(Duration::from_millis(1));
        }
        inner.handle_ops_done();
        inner.deferred_ui = None;
    }

    #[test]
    fn bl093_undo_and_redo_are_refused_while_an_operation_uses_the_same_folders() {
        let t = RefreshTestApp::new("undo-inflight", 0);
        let mut inner = t.app.state.borrow_mut();
        for d in ["src\\X", "dest\\X", "origin"] {
            std::fs::create_dir_all(t.root.join(d)).unwrap();
        }
        std::fs::write(t.root.join("src\\X\\new.txt"), "new").unwrap();
        let id = |rel: &str| capture_file_identity(&t.wide(rel));
        std::fs::write(t.root.join("dest\\r2"), "r").unwrap();
        // Each step uses the folder that the copy goes into, one of its parents, or its source.
        let steps = |name: &str| match name {
            "move" => UndoOp::Move {
                items: vec![(t.wide("origin\\X"), t.wide("dest\\X"))],
                identities: vec![id("dest\\X")],
            },
            "move of the destination" => UndoOp::Move {
                items: vec![(t.wide("origin\\dest"), t.wide("dest"))],
                identities: vec![id("dest")],
            },
            "rename of the source" => UndoOp::Rename {
                dir: t.wide("src"),
                old_name: "older".into(),
                new_name: "X".into(),
                identity: id("src\\X"),
            },
            "multi-rename of the destination" => UndoOp::BatchRename {
                dir: WidePath::from_os_str(t.root.as_os_str()),
                items: vec![("d1".into(), "dest".into())],
                identities: vec![id("dest")],
            },
            "new folder" => UndoOp::NewFolder {
                path: t.wide("dest\\X"),
                identity: id("dest\\X"),
            },
            "delete" => UndoOp::Recycle {
                pairs: vec![(t.wide("dest\\X\\a.txt"), WidePath::from_slice(&[]))],
                identities: Vec::new(),
            },
            _ => panic!("no such step"),
        };
        let names = [
            "move",
            "move of the destination",
            "rename of the source",
            "multi-rename of the destination",
            "new folder",
            "delete",
        ];
        during_a_copy(&t, &mut inner, "src\\X", "dest", |inner| {
            for name in names {
                for is_undo in [true, false] {
                    inner.undo_stack.clear();
                    inner.status_banner_notice = None;
                    if is_undo {
                        inner.undo_stack.push(steps(name));
                        inner.perform_undo();
                    } else {
                        inner.undo_stack.push_redo(steps(name));
                        inner.perform_redo();
                    }
                    let tag = format!("{name}, undo: {is_undo}");
                    let notice = inner.status_banner_notice.take().unwrap_or_default();
                    assert!(notice.contains("same files"), "{tag}: {notice}");
                    assert!(!inner.is_history_step_pending(), "{tag}");
                    let left = (inner.undo_stack.undo_len(), inner.undo_stack.redo_len());
                    assert_eq!(left, if is_undo { (1, 0) } else { (0, 1) }, "{tag}");
                    assert!(t.root.join("dest\\X").is_dir(), "{tag}");
                    assert!(t.root.join("src\\X\\new.txt").is_file(), "{tag}");
                }
            }
            // A step elsewhere is not held up.
            inner.undo_stack.clear();
            let dir = create_new_folder(&t.work_path(), "elsewhere").unwrap();
            inner.undo_stack.push(UndoOp::NewFolder {
                identity: capture_file_identity(&dir),
                path: dir,
            });
            inner.perform_undo();
            assert!(inner.is_history_step_pending());
            // Used once the copy is over.
            inner.undo_stack.push(steps("move"));
        });
        assert_eq!(t.undo(&mut inner), None);
        assert!(t.root.join("origin\\X").is_dir());
        assert!(!t.work.join("elsewhere").exists());
    }

    #[test]
    fn bl093_undo_waits_for_the_result_of_a_merge_that_just_finished() {
        let t = RefreshTestApp::new("undo-merged", 0);
        let mut inner = t.app.state.borrow_mut();
        for d in ["src\\X", "dest\\X", "origin"] {
            std::fs::create_dir_all(t.root.join(d)).unwrap();
        }
        std::fs::write(t.root.join("src\\X\\new.txt"), "new").unwrap();
        inner.undo_stack.push(UndoOp::Move {
            items: vec![(t.wide("origin\\X"), t.wide("dest\\X"))],
            identities: vec![capture_file_identity(&t.wide("dest\\X"))],
        });
        assert!(inner.dispatch_transfer(vec![t.wide("src\\X")], t.wide("dest"), false, None));
        let ops = Arc::clone(inner.ops_sta.as_ref().unwrap());
        let ctrl = ops.active_transfer().unwrap();
        let deadline = Instant::now() + 3 * REFRESH_WAIT_MAX;
        while ctrl.take_pending_conflict().is_none() {
            assert!(Instant::now() < deadline, "no conflict question");
            std::thread::sleep(Duration::from_millis(1));
        }
        ctrl.resolve_conflict(crate::shell::transfer::ConflictDecision {
            resolution: crate::shell::transfer::ConflictResolution::Replace,
            apply_all: false,
        });
        while ops.is_busy() {
            assert!(Instant::now() < deadline, "the copy did not finish");
            std::thread::sleep(Duration::from_millis(1));
        }
        inner.perform_undo();
        assert_eq!(inner.undo_stack.undo_len(), 1);
        assert_eq!(t.finish_ops(&mut inner), None);
        assert_eq!(inner.undo_stack.undo_len(), 0, "a merge clears the history");
        assert_eq!(t.read("dest\\X\\new.txt").as_deref(), Some("new"));
    }

    #[test]
    fn bl099_an_elevated_copy_or_move_clears_the_undo_history() {
        let t = RefreshTestApp::new("undo-elevated", 0);
        let mut inner = t.app.state.borrow_mut();
        let failed = |nothing_started| {
            Err(ElevatedFailure {
                message: "Operation was cancelled.".to_string(),
                nothing_started,
            })
        };
        for (verb, result, clears) in [
            (ElevatedVerb::Move, Ok(()), true),
            (ElevatedVerb::Move, failed(false), true),
            (ElevatedVerb::Move, failed(true), false),
            (ElevatedVerb::Copy, Ok(()), true),
            (ElevatedVerb::Copy, failed(false), true),
            (ElevatedVerb::Copy, failed(true), false),
            (ElevatedVerb::Delete, Ok(()), false),
        ] {
            let tag = format!("{verb:?} {result:?}");
            let is_ok = result.is_ok();
            let _ = std::fs::remove_dir_all(t.root.join("dest"));
            let _ = std::fs::remove_dir_all(t.work.join("older"));
            inner.undo_stack.clear();
            t.move_to_dest(&mut inner, &["a.txt"]);
            t.push_older_step(&mut inner);
            assert_eq!(t.undo(&mut inner), None);
            // One queued undo, and one move that finished while administrator rights were used.
            inner.perform_undo();
            std::fs::write(t.work.join("b.txt"), "b").unwrap();
            assert!(inner.dispatch_transfer(
                vec![t.wide("work\\b.txt")],
                t.wide("dest"),
                true,
                None
            ));
            inner.finish_elevated_op(verb, result);
            let msg = match inner.deferred_ui.take() {
                Some(DeferredUiAction::MessageError { msg, .. }) => msg,
                _ => inner.status_banner_notice.clone().unwrap_or_default(),
            };
            assert_eq!(msg.contains("cancelled"), !is_ok, "{tag}: {msg}");
            assert_eq!(
                msg.contains("undo steps were cleared"),
                clears,
                "{tag}: {msg}"
            );
            assert_eq!(t.finish_ops(&mut inner), None);
            let left = (inner.undo_stack.undo_len(), inner.undo_stack.redo_len());
            // Without the clearing, the finished move is a step, and as a new one it ends all redo.
            assert_eq!(left, if clears { (0, 0) } else { (1, 0) }, "{tag}");
            // Steps that are made afterwards count again.
            let len = inner.undo_stack.undo_len();
            t.push_older_step(&mut inner);
            std::fs::write(t.work.join("c.txt"), "c").unwrap();
            assert!(inner.dispatch_transfer(
                vec![t.wide("work\\c.txt")],
                t.wide("dest"),
                true,
                None
            ));
            assert_eq!(t.finish_ops(&mut inner), None);
            assert_eq!(inner.undo_stack.undo_len(), len + 2, "{tag}");
        }
    }

    #[test]
    fn bl080_a_step_is_checked_when_it_runs_and_holds_back_the_next_one() {
        let t = RefreshTestApp::new("undo-late", 0);
        let mut inner = t.app.state.borrow_mut();
        std::fs::create_dir_all(t.root.join("src\\X")).unwrap();
        std::fs::create_dir_all(t.root.join("dest\\X")).unwrap();
        let id = |rel: &str| capture_file_identity(&t.wide(rel));
        let replace = |rel: &str| {
            std::fs::rename(t.root.join(rel), t.root.join(format!("{rel}.old"))).unwrap();
            std::fs::write(t.root.join(rel), "foreign").unwrap();
        };
        // Each case: the step, what the user does while it waits, and what must be left after it.
        for case in ["new file", "new folder", "multi-rename", "move"] {
            t.push_older_step(&mut inner);
            let (step, file) = match case {
                "new file" => {
                    let path = create_new_text_file(&t.work_path()).unwrap();
                    let step = UndoOp::NewFile {
                        stamp: capture_file_stamp(&path),
                        path: path.clone(),
                        contents: None,
                    };
                    (step, format!("work\\{}", path.display_name()))
                }
                "new folder" => {
                    let path = create_new_folder(&t.work_path(), "made").unwrap();
                    let identity = capture_file_identity(&path);
                    (UndoOp::NewFolder { path, identity }, "work\\made\\f".into())
                }
                "multi-rename" => {
                    std::fs::write(t.work.join("b.txt"), "b").unwrap();
                    let step = UndoOp::BatchRename {
                        dir: t.work_path(),
                        items: vec![("a.txt".into(), "b.txt".into())],
                        identities: vec![id("work\\b.txt")],
                    };
                    (step, "work\\b.txt".into())
                }
                _ => {
                    std::fs::write(t.work.join("m.txt"), "m").unwrap();
                    let step = UndoOp::Move {
                        items: vec![(t.wide("m.txt"), t.wide("work\\m.txt"))],
                        identities: vec![id("work\\m.txt")],
                    };
                    (step, "work\\m.txt".into())
                }
            };
            inner.undo_stack.push(step);
            during_a_copy(&t, &mut inner, "src\\X", "dest", |inner| {
                inner.perform_undo();
                assert!(inner.is_history_step_pending(), "{case}");
                match case {
                    "new file" | "new folder" => {
                        std::fs::write(t.root.join(&file), "foreign").unwrap()
                    }
                    _ => replace(&file),
                }
                // Neither the next undo nor a redo may overtake it.
                inner.undo_stack.push_redo(UndoOp::NewFolder {
                    path: t.wide("work\\redone"),
                    identity: None,
                });
                for is_undo in [true, false] {
                    inner.status_banner_notice = None;
                    if is_undo {
                        inner.perform_undo();
                    } else {
                        inner.perform_redo();
                    }
                    let notice = inner.status_banner_notice.take().unwrap_or_default();
                    assert!(notice.contains("current undo or redo"), "{case}: {notice}");
                }
                inner.undo_stack.pop_redo();
                assert_eq!(inner.undo_stack.undo_len(), 1, "{case}");
            });
            assert_eq!(t.read(&file).as_deref(), Some("foreign"), "{case}");
            assert!(!t.root.join("work\\redone").exists(), "{case}");
            assert!(!t.root.join("m.txt").exists() && !t.work.join("a.txt").exists());
            // The refused step is gone, and the older one works.
            assert_eq!(inner.undo_stack.undo_len(), 1, "{case}");
            assert_eq!(inner.undo_stack.redo_len(), 0, "{case}");
            assert_eq!(t.undo(&mut inner), None, "{case}");
            assert!(!t.work.join("older").exists(), "{case}");
        }
    }

    fn selection(inner: &WindowInner) -> Vec<String> {
        let mut names: Vec<String> = shown(inner)
            .selected_keys
            .iter()
            .map(|k| String::from_utf16_lossy(k.as_slice()))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn bl080_renamed_and_returned_items_are_selected_after_undo_and_redo() {
        let t = RefreshTestApp::new("undo-select", 4);
        let names = |new: &str| [0, 2].map(|i| format!("{new}_{i:04}.txt"));
        let dir = t.work_path();
        let pairs: Vec<_> = std::iter::zip(names("item"), names("new")).collect();
        let settle = |what: &str, want: &[String]| {
            t.pump_until(what, |inner| {
                assert!(inner.deferred_ui.is_none());
                refresh_is_over(inner)
                    && inner.pending_op_meta.is_empty()
                    && selection(inner) == want
            });
        };
        // Finishes the operation without window messages, because an error would open a dialog.
        let act = |what: &dyn Fn(&mut WindowInner)| {
            let mut inner = t.app.state.borrow_mut();
            what(&mut inner);
            assert_eq!(t.finish_ops(&mut inner), None);
        };
        t.select(&["item_0000.txt", "item_0002.txt"]);
        let paths = names("item").map(|n| t.wide(&format!("work\\{n}")));
        act(&|inner| {
            inner.dispatch_multi_rename(&dir, &pairs, ChosenItems::read(paths.to_vec()));
        });
        settle("the rename", &names("new"));
        act(&|inner| {
            inner.perform_undo();
            // As after a refresh that already shows the new names.
            let idx = inner.active_tab;
            let view = inner.tabs[idx].committed.as_mut().unwrap();
            view.selected_keys.clear();
            inner.sync_active_view_to_listview(true, false);
        });
        settle("the undone rename", &names("item"));
        assert_eq!(
            shown(&t.app.state.borrow()).focused_key,
            Some(key("item_0000.txt"))
        );
        act(&|inner| inner.perform_redo());
        settle("the repeated rename", &names("new"));

        // A single rename.
        {
            let mut inner = t.app.state.borrow_mut();
            std::fs::rename(t.work.join("item_0001.txt"), t.work.join("one.txt")).unwrap();
            let identity = capture_file_identity(&t.wide("work\\one.txt"));
            inner.undo_stack.push(UndoOp::Rename {
                dir: t.work_path(),
                old_name: "item_0001.txt".into(),
                new_name: "one.txt".into(),
                identity,
            });
            inner.start_in_place_refresh(0, true);
        }
        t.pump_until("the single name", |inner| {
            refresh_is_over(inner) && shown(inner).snapshot.find_by_key(&key("one.txt")).is_some()
        });
        t.select(&["one.txt"]);
        act(&|inner| inner.perform_undo());
        settle("the undone single rename", &["item_0001.txt".to_string()]);

        // Items that come back, with nothing selected.
        t.select(&[]);
        std::fs::create_dir(t.root.join("dest")).unwrap();
        act(&|inner| {
            let sources = vec![t.wide("work\\item_0001.txt"), t.wide("work\\item_0003.txt")];
            assert!(inner.dispatch_transfer(sources, t.wide("dest"), true, None));
        });
        t.pump_until("the move", |inner| {
            refresh_is_over(inner)
                && inner.pending_op_meta.is_empty()
                && shown(inner).ordered_indices.len() == 2
        });
        act(&|inner| inner.perform_undo());
        let back = ["item_0001.txt", "item_0003.txt"].map(String::from);
        settle("the undone move", &back);
    }

    /// Administrator rights would be used by path only, on whatever is there by then.
    #[test]
    fn bl067_a_denied_undo_or_redo_is_not_offered_to_the_administrator() {
        let t = RefreshTestApp::new("undo-denied", 0);
        let mut inner = t.app.state.borrow_mut();
        let ops = inner.ensure_ops_sta();
        let path = t.wide("work\\a.txt");
        let new_file = UndoOp::NewFile {
            path: path.clone(),
            stamp: None,
            contents: None,
        };
        let delete = UndoOp::Recycle {
            pairs: vec![(
                path.clone(),
                WidePath::from_str_lossless(r"C:\nobin\$R1.txt"),
            )],
            identities: vec![None],
        };
        for (id, transition) in [
            (901, PendingUndoTransition::Undo(new_file)),
            (902, PendingUndoTransition::Redo(delete)),
        ] {
            let kept_selection = Some(inner.keep_selection());
            inner.pending_op_meta.insert(
                id,
                PendingOpMeta {
                    sources: vec![path.clone()],
                    dest: None,
                    suppress_undo: true,
                    undo_transition: Some(transition),
                    kept_selection,
                },
            );
            ops.push_result(crate::shell::ops_sta::WriteResult {
                operation_id: id,
                verb: WriteVerb::Recycle,
                outcomes: vec![ItemOutcome {
                    source: path.to_string_lossy(),
                    destination: None,
                    status: ItemStatus::Failed(0x8007_0005_u32 as i32),
                }],
                aborted: false,
                affected_locations: Vec::new(),
                error_message: None,
                completed_pairs: Vec::new(),
                identities: Vec::new(),
                archive_password_needed: None,
                recycle_vetoed: Vec::new(),
                merged_into_existing: false,
                child_problems: Default::default(),
                refusal: None,
            });
            let msg = t.finish_ops(&mut inner).expect("the user must be told");
            assert!(msg.contains("a.txt"), "{msg}");
        }
    }

    /// The user chose the items before a dialog, and one of them is another file by now.
    #[test]
    fn bl080_items_that_changed_while_a_dialog_was_open_are_left_alone() {
        let t = RefreshTestApp::new("chosen", 3);
        let mut inner = t.app.state.borrow_mut();
        std::fs::create_dir(t.root.join("dest")).unwrap();
        let names = ["item_0000.txt", "item_0001.txt", "item_0002.txt"];
        let paths = names.map(|n| t.wide(&format!("work\\{n}")));
        let choose = || {
            let chosen = ChosenItems::read(paths.to_vec());
            // The dialog is open for longer than this takes.
            chosen.identity(&paths[0]);
            chosen
        };
        let pairs = names.map(|n| (n.to_string(), format!("new_{n}")));

        let chosen = choose();
        std::fs::rename(t.work.join(names[1]), t.root.join("original")).unwrap();
        std::fs::write(t.work.join(names[1]), "foreign").unwrap();
        let refused = |inner: &mut WindowInner, what: &str| {
            let msg = t.finish_ops(inner).expect("the user must be told");
            assert!(
                msg.contains("was replaced after selection"),
                "{what}: {msg}"
            );
            assert!(!inner.undo_stack.can_undo(), "{what}");
            assert_eq!(std::fs::read_dir(t.root.join("dest")).unwrap().count(), 0);
            for n in names {
                assert!(t.work.join(n).is_file(), "{what}: {n}");
            }
        };
        for is_move in [true, false] {
            let dest = t.wide("dest");
            let items = Some(chosen.clone());
            inner.dispatch_checked_transfer(paths.to_vec(), dest, is_move, None, items);
            refused(&mut inner, "transfer");
        }
        inner.dispatch_multi_rename(&t.work_path(), &pairs, chosen);
        refused(&mut inner, "rename");

        // Unchanged items go through, and a move can be undone.
        inner.dispatch_multi_rename(&t.work_path(), &pairs, choose());
        assert_eq!(t.finish_ops(&mut inner), None);
        assert_eq!(
            t.read("work\\new_item_0001.txt").as_deref(),
            Some("foreign")
        );
        assert_eq!(t.undo(&mut inner), None);
        let items = Some(choose());
        inner.dispatch_checked_transfer(paths.to_vec(), t.wide("dest"), true, None, items);
        assert_eq!(t.finish_ops(&mut inner), None);
        assert_eq!(t.read("dest\\item_0001.txt").as_deref(), Some("foreign"));
        assert_eq!(t.undo(&mut inner), None);
        assert_eq!(t.read("work\\item_0001.txt").as_deref(), Some("foreign"));
    }

    /// Delete would act on items that are selected again behind the user's back.
    #[test]
    fn bl080_items_deselected_while_a_step_waits_are_not_selected_again() {
        let t = RefreshTestApp::new("undo-deselect", 4);
        let act = |what: &dyn Fn(&mut WindowInner), selected_meanwhile: &[&str]| {
            let mut inner = t.app.state.borrow_mut();
            what(&mut inner);
            let idx = inner.active_tab;
            let view = inner.tabs[idx].committed.as_mut().unwrap();
            view.selected_keys = selected_meanwhile.iter().map(|n| key(n)).collect();
            inner.sync_active_view_to_listview(true, false);
            assert_eq!(t.finish_ops(&mut inner), None);
        };
        let settle = |what: &str, renamed: &str, want: &[&str]| {
            t.pump_until(what, |inner| {
                assert!(inner.deferred_ui.is_none());
                refresh_is_over(inner)
                    && inner.pending_op_meta.is_empty()
                    && shown(inner).snapshot.find_by_key(&key(renamed)).is_some()
            });
            assert_eq!(selection(&t.app.state.borrow()), want, "{what}");
        };
        let (old, new) = ("item_0000.txt", "new_0000.txt");
        let others = ["item_0001.txt", "item_0002.txt"];
        let pairs = [(old.to_string(), new.to_string())];
        let chosen = ChosenItems::read(vec![t.wide("work\\item_0000.txt")]);
        act(
            &|inner| inner.dispatch_multi_rename(&t.work_path(), &pairs, chosen.clone()),
            &[],
        );
        settle("the rename", new, &[]);

        t.select(&[others[0], others[1], new]);
        act(&|inner| inner.perform_undo(), &[new]);
        settle("only the renamed item is left", old, &[old]);

        t.select(&[old, others[0], others[1]]);
        act(&|inner| inner.perform_redo(), &[others[0]]);
        settle("only another item is left", new, &[others[0]]);

        // The old name is dropped by a refresh, not by the user.
        t.select(&[others[0], others[1], new]);
        act(&|inner| inner.perform_undo(), &others);
        settle("a refresh came first", old, &[old, others[0], others[1]]);
    }

    /// The worker reports the item that it restored, and nothing about the other one.
    #[test]
    fn bl080_a_problem_of_a_step_is_shown_whatever_the_totals_say() {
        let t = RefreshTestApp::new("undo-silent", 0);
        let mut inner = t.app.state.borrow_mut();
        let ops = inner.ensure_ops_sta();
        let in_bin = |n: &str| WidePath::from_str_lossless(&format!(r"C:\nobin\{n}"));
        let pairs = vec![
            (t.wide("work\\a.txt"), in_bin("$R1.txt")),
            (t.wide("work\\b.txt"), in_bin("$R2.txt")),
        ];
        let undo = PendingUndoTransition::Undo(UndoOp::Recycle {
            pairs,
            identities: vec![None; 2],
        });
        let meta = PendingOpMeta {
            sources: vec![in_bin("$R1.txt"), in_bin("$R2.txt")],
            dest: None,
            suppress_undo: true,
            undo_transition: Some(undo),
            kept_selection: None,
        };
        inner.pending_op_meta.insert(901, meta);
        ops.push_result(crate::shell::ops_sta::WriteResult {
            operation_id: 901,
            verb: WriteVerb::RestoreRecycle,
            outcomes: vec![ItemOutcome {
                source: in_bin("$R1.txt").to_string_lossy(),
                destination: Some(t.wide("work\\a.txt").to_string_lossy()),
                status: ItemStatus::Completed,
            }],
            aborted: false,
            affected_locations: Vec::new(),
            error_message: None,
            completed_pairs: Vec::new(),
            identities: Vec::new(),
            archive_password_needed: None,
            recycle_vetoed: Vec::new(),
            merged_into_existing: false,
            child_problems: Default::default(),
            refusal: None,
        });
        let msg = t.finish_ops(&mut inner).expect("the user must be told");
        assert!(msg.contains("b.txt") && !msg.contains("a.txt"), "{msg}");
    }

    #[test]
    fn a_refresh_that_finds_nothing_new_leaves_the_list_alone() {
        let t = RefreshTestApp::new("refresh-same", 100);
        let before = Arc::clone(&shown(&t.app.state.borrow()).snapshot);
        t.app.state.borrow_mut().execute_command(Command::Refresh);
        assert!(t.app.state.borrow().refresh.is_some());
        t.pump_until("the refresh", |inner| refresh_is_over(inner));
        let inner = t.app.state.borrow();
        assert!(Arc::ptr_eq(&before, &shown(&inner).snapshot));
    }

    #[test]
    fn sorting_during_a_refresh_applies_to_the_new_listing() {
        let t = RefreshTestApp::new("refresh-sort", 100);
        std::fs::write(t.work.join("zz_biggest.txt"), vec![b'x'; 5000]).unwrap();
        {
            let mut inner = t.app.state.borrow_mut();
            inner.start_in_place_refresh(0, true);
            inner.execute_command(Command::SortBy(SortColumn::Size));
            if shown(&inner).sort.direction == SortDirection::Ascending {
                inner.execute_command(Command::SortBy(SortColumn::Size));
            }
        }
        t.pump_until("the refresh", |inner| refresh_is_over(inner));
        let inner = t.app.state.borrow();
        let view = shown(&inner);
        assert_eq!(view.ordered_indices.len(), 101);
        let first = view.entry_index_at_row(0).unwrap();
        assert_eq!(view.snapshot.entry_key(first), key("zz_biggest.txt"));
    }

    #[test]
    fn changes_soon_after_a_load_are_shown_after_the_wait() {
        let t = RefreshTestApp::new("refresh-wait", 100);
        let tab_id = t.app.state.borrow().active_tab().tab_id;
        std::fs::write(t.work.join("new.txt"), b"x").unwrap();
        let due = Instant::now() + Duration::from_millis(1500);
        {
            let mut inner = t.app.state.borrow_mut();
            inner.refresh_not_before = Some((tab_id, due));
            inner.handle_watcher_dirty(&t.work_path());
            // Unless this thread was held up for so long that the wait is over.
            if Instant::now() < due {
                assert!(inner.refresh.is_none(), "the wait is not over");
                assert!(inner.active_tab().last_dirty);
            }
        }
        t.pump_until("the new file", |inner| {
            shown(inner).ordered_indices.len() == 101
        });
        assert!(Instant::now() >= due);
    }

    #[test]
    fn a_failed_refresh_reports_the_error_and_the_next_one_recovers() {
        let t = RefreshTestApp::new("refresh-fail", 100);
        t.select(&["item_0050.txt"]);
        {
            let mut inner = t.app.state.borrow_mut();
            inner.start_in_place_refresh(0, true);
            let refresh = inner.refresh.as_ref().unwrap();
            let failure = ReadEvent::Failure {
                tab_id: refresh.tab_id | REFRESH_JOB_BIT,
                nav_gen: refresh.generation,
                title: "Access denied".to_string(),
                detail: String::new(),
            };
            inner.handle_job_event(JobEvent::Read(failure));
            assert!(inner.refresh.is_none());
            let error = inner.active_tab().error.as_ref().unwrap();
            assert_eq!(error.title, "Access denied");
            assert_eq!(shown(&inner).ordered_indices.len(), 100);
            inner.execute_command(Command::Refresh);
        }
        t.pump_until("the folder to load again", |inner| {
            inner.active_tab().error.is_none() && refresh_is_over(inner)
        });
        let inner = t.app.state.borrow();
        assert_eq!(shown(&inner).ordered_indices.len(), 100);
        assert_eq!(
            shown(&inner).selected_keys,
            HashSet::from([key("item_0050.txt")])
        );
    }

    #[test]
    fn a_refresh_that_cannot_be_sorted_keeps_the_old_list_and_a_later_one_works() {
        let t = RefreshTestApp::new("refresh-panic", 100);
        t.select(&["item_0050.txt"]);
        std::fs::write(t.work.join("new.txt"), b"x").unwrap();
        // Starts a refresh that waits for its sorted list, and returns the answer of a worker
        // that panicked on it.
        let start = |inner: &mut WindowInner| {
            inner.start_in_place_refresh(0, false);
            inner.request_refresh_projection();
            let refresh = inner.refresh.as_ref().unwrap();
            (refresh.tab_id | REFRESH_JOB_BIT, refresh.generation)
        };
        // `view_rev` counts the requests of one refresh.
        let failed = |tab_id, nav_gen, view_rev| JobEvent::ProjectionFailed {
            tab_id,
            nav_gen,
            view_rev,
        };
        {
            let mut inner = t.app.state.borrow_mut();
            let view_rev = inner.active_tab().view_rev;
            let (job, generation) = start(&mut inner);
            inner.handle_job_event(failed(job, generation - 1, 1));
            assert!(inner.refresh.is_some(), "an older refresh failed");

            inner.handle_job_event(failed(job, generation, 1));
            assert!(inner.refresh.is_none());
            assert!(inner.status_banner_notice.is_some());
            assert!(inner.active_tab().error.is_none());
            assert_eq!(inner.active_tab().view_rev, view_rev);
            let view = shown(&inner);
            assert_eq!(view.ordered_indices.len(), 100);
            assert_eq!(view.selected_keys, HashSet::from([key("item_0050.txt")]));

            // Sorted differently in the meantime: tried again that way instead.
            let (job, generation) = start(&mut inner);
            inner.execute_command(Command::SortBy(SortColumn::Size));
            inner.handle_job_event(failed(job, generation, 1));
            assert!(inner.refresh.is_some());
            inner.handle_job_event(failed(job, generation, 1));
            assert!(inner.refresh.is_some(), "an older request failed");
            inner.handle_job_event(failed(job, generation, 2));
            assert!(inner.refresh.is_none());

            // A change that came in during the failed refresh starts the next one by itself.
            let (job, generation) = start(&mut inner);
            inner.handle_watcher_dirty(&t.work_path());
            inner.handle_job_event(failed(job, generation, 1));
        }
        t.pump_until("the new file", |inner| {
            shown(inner).ordered_indices.len() == 101 && refresh_is_over(inner)
        });
        assert_eq!(
            shown(&t.app.state.borrow()).selected_keys,
            HashSet::from([key("item_0050.txt")])
        );
    }

    #[test]
    fn a_refresh_does_not_stop_the_loading_of_shell_properties() {
        let t = RefreshTestApp::new("refresh-props", 10);
        let column = "System.FileOwner".to_string();
        {
            let mut inner = t.app.state.borrow_mut();
            let mut columns = inner.settings.effective_details_columns();
            columns.push(column.clone());
            inner.apply_details_columns(columns);
            assert!(!inner.shell_prop_pending.is_empty());
            let pending = inner.shell_prop_pending.clone();
            std::fs::write(t.work.join("new.txt"), b"x").unwrap();
            inner.start_in_place_refresh(0, true);
            assert_eq!(inner.shell_prop_pending, pending);
        }
        t.pump_until("the properties of all rows", |inner| {
            let view = shown(inner);
            let needed = [column.clone()];
            view.ordered_indices.len() == 11
                && (0..11).all(|i| {
                    let key = thumb_cache_key(view, i);
                    inner.listview.has_shell_props_for_key(&key, &needed)
                })
        });
        assert!(t.app.state.borrow().shell_prop_pending.is_empty());
    }

    #[test]
    fn leaving_during_a_refresh_drops_it_and_coming_back_makes_up_for_it() {
        let t = RefreshTestApp::new("refresh-leave", 100);
        t.select(&["item_0050.txt"]);
        let sub = t.root.join("other");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("only.txt"), b"x").unwrap();
        std::fs::write(t.work.join("new.txt"), b"x").unwrap();
        let sub_loc = Location::FsPath(WidePath::from_os_str(sub.as_os_str()));

        // To another tab and back.
        {
            let mut inner = t.app.state.borrow_mut();
            inner.start_in_place_refresh(0, true);
            inner.open_tab(sub_loc.clone(), true);
            assert!(inner.refresh.is_none());
        }
        t.pump_until("the other tab", |inner| {
            inner
                .active_tab()
                .committed
                .as_ref()
                .is_some_and(|v| v.ordered_indices.len() == 1)
                && refresh_is_over(inner)
        });
        t.app.state.borrow_mut().switch_to_tab(0);
        t.pump_until("the first tab", |inner| {
            shown(inner).ordered_indices.len() == 101 && refresh_is_over(inner)
        });
        assert_eq!(
            shown(&t.app.state.borrow()).selected_keys,
            HashSet::from([key("item_0050.txt")])
        );

        // To another folder, given up before it opens: the changed list is still refreshed.
        std::fs::write(t.work.join("newer.txt"), b"x").unwrap();
        {
            let mut inner = t.app.state.borrow_mut();
            inner.start_in_place_refresh(0, true);
            inner.start_navigation(0, sub_loc, None, None);
            assert!(inner.refresh.is_none());
            inner.execute_command(Command::CancelPending);
        }
        t.pump_until("the refresh after cancelling", |inner| {
            shown(inner).ordered_indices.len() == 102 && refresh_is_over(inner)
        });
    }

    #[test]
    fn a_created_item_is_selected_after_the_refresh_unless_the_user_selects_another() {
        let t = RefreshTestApp::new("refresh-reveal", 100);
        t.select(&["item_0050.txt"]);
        let reveal = |name: &str| {
            std::fs::write(t.work.join(name), b"x").unwrap();
            let name: Vec<u16> = name.encode_utf16().collect();
            t.app.state.borrow_mut().reveal_created_or_renamed(
                &t.work_path(),
                &name,
                "Created text file",
            );
        };
        reveal("zz_new.txt");
        // A change notice for the same file must not undo the selection.
        t.app
            .state
            .borrow_mut()
            .handle_watcher_dirty(&t.work_path());
        t.pump_until("the new file", |inner| {
            shown(inner).ordered_indices.len() == 101 && refresh_is_over(inner)
        });
        {
            let inner = t.app.state.borrow();
            assert_eq!(
                shown(&inner).selected_keys,
                HashSet::from([key("zz_new.txt")])
            );
            assert_eq!(shown(&inner).focused_key, Some(key("zz_new.txt")));
            assert!(inner.listview.is_row_visible(100));
        }

        reveal("zzz_newer.txt");
        t.select(&["item_0007.txt"]);
        t.pump_until("the newer file", |inner| {
            shown(inner).ordered_indices.len() == 102 && refresh_is_over(inner)
        });
        assert_eq!(
            shown(&t.app.state.borrow()).selected_keys,
            HashSet::from([key("item_0007.txt")])
        );
    }

    #[test]
    fn a_refresh_waits_for_a_rename_in_progress() {
        let t = RefreshTestApp::new("refresh-rename", 100);
        t.select(&["item_0050.txt"]);
        std::fs::write(t.work.join("new.txt"), b"x").unwrap();
        {
            let mut inner = t.app.state.borrow_mut();
            inner.start_in_place_refresh(0, true);
            inner.begin_inline_rename();
            assert!(inner.inline_mode.is_some());
        }
        t.pump_until("the refresh to end", |inner| inner.refresh.is_none());
        {
            let inner = t.app.state.borrow();
            assert_eq!(shown(&inner).ordered_indices.len(), 100);
            assert!(inner.active_tab().needs_reconcile);
        }
        t.app.cancel_inline_edit();
        t.pump_until("the new file", |inner| {
            shown(inner).ordered_indices.len() == 101
        });
    }

    fn rows(inner: &WindowInner) -> usize {
        shown(inner).ordered_indices.len()
    }

    /// Opens another folder with `files` items in a new tab and waits until it is shown.
    fn open_other_tab(t: &RefreshTestApp, files: usize) {
        let dir = t.root.join("other");
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..files {
            std::fs::write(dir.join(format!("other_{i:02}.txt")), b"x").unwrap();
        }
        let loc = Location::FsPath(WidePath::from_os_str(dir.as_os_str()));
        t.app.state.borrow_mut().open_tab(loc, true);
        t.pump_until("the other tab", |inner| {
            inner.active_tab().committed.is_some() && rows(inner) == files && refresh_is_over(inner)
        });
    }

    /// Every queued cut-paste tells its own source, and only if all of its files were moved.
    #[test]
    fn bl088_each_pasted_cut_reports_to_its_own_source() {
        use crate::shell::clipboard::testing::Source;
        let t = RefreshTestApp::new("queued-cuts", 4);
        std::fs::create_dir(t.root.join("dest")).unwrap();
        let (sources, told): (Vec<_>, Vec<_>) = (0..4).map(|_| Source::create()).unzip();
        let mut sources = sources.into_iter();
        {
            let mut inner = t.app.state.borrow_mut();
            let mut paste = |inner: &mut WindowInner, name: &str| {
                let files = vec![
                    t.wide("work")
                        .join_child(&name.encode_utf16().collect::<Vec<_>>()),
                ];
                assert!(inner.dispatch_transfer(files, t.wide("dest"), true, sources.next()));
            };
            // The first stays the active one until all are queued.
            for name in ["item_0000.txt", "gone.txt", "item_0001.txt"] {
                paste(&mut inner, name);
            }
            assert_eq!(inner.pasted_cuts.len(), 3);
            finish_file_worker(&mut inner);
            assert!(inner.pasted_cuts.is_empty());
            inner.deferred_ui = None;

            // A copy never says that the source may delete its files.
            let files = vec![t.wide("work\\item_0002.txt")];
            assert!(inner.dispatch_transfer(files, t.wide("dest"), false, sources.next()));
            finish_file_worker(&mut inner);
        }
        assert!(told.iter().all(|t| t.borrow().is_empty()), "still borrowed");
        finish_pasted_cuts(&t.app.state);
        let moved = [DROPEFFECT_MOVE.0; 2];
        assert_eq!(told[0].borrow()[..], moved);
        assert!(told[1].borrow().is_empty(), "nothing was moved");
        assert_eq!(told[2].borrow()[..], moved);
        assert!(told[3].borrow().is_empty(), "only copied");
    }

    #[test]
    fn bl088_a_prompt_that_closes_leaves_the_one_below_it_open() {
        let t = RefreshTestApp::new("nested-prompt", 0);
        let open = || t.app.state.borrow().in_modal_prompt;
        {
            let _outer = ModalPromptGuard::enter(&t.app.state);
            {
                let _inner = ModalPromptGuard::enter(&t.app.state);
                assert!(open());
            }
            assert!(open(), "the outer prompt is still open");
        }
        assert!(!open());
    }

    /// Types into the filter box. The timer that applies the text has not run yet.
    fn type_filter(t: &RefreshTestApp, text: &str) {
        let edit = t.app.state.borrow().edit_filter;
        set_window_text_str(edit, text);
    }

    #[test]
    fn bl088_filter_text_stays_in_the_tab_it_was_typed_in() {
        let t = RefreshTestApp::new("filter-switch", 20);
        open_other_tab(&t, 5);
        t.app.state.borrow_mut().switch_to_tab(0);
        t.pump_until("the first tab", |inner| {
            rows(inner) == 20 && refresh_is_over(inner)
        });
        let box_text = |inner: &WindowInner| get_window_text_string(inner.edit_filter);

        type_filter(&t, "item_0001");
        {
            let mut inner = t.app.state.borrow_mut();
            assert_eq!(inner.tabs[0].saved_filter, "", "the timer still waits");
            inner.switch_to_tab(1);
            assert_eq!(inner.tabs[0].saved_filter, "item_0001");
            assert_eq!(inner.tabs[1].saved_filter, "");
            assert_eq!(box_text(&inner), "");
            assert!(unsafe { KillTimer(Some(inner.hwnd), IDT_FILTER_DEBOUNCE) }.is_err());
        }
        t.pump_until("the other tab", |inner| {
            rows(inner) == 5 && refresh_is_over(inner)
        });
        t.app.state.borrow_mut().switch_to_tab(0);
        t.pump_until("the filtered tab", |inner| {
            rows(inner) == 1 && refresh_is_over(inner)
        });
        assert_eq!(box_text(&t.app.state.borrow()), "item_0001");

        // A tab that is closed and opened again has it too.
        type_filter(&t, "item_000");
        {
            let mut inner = t.app.state.borrow_mut();
            inner.close_tab(0);
            assert_eq!(inner.active_tab().saved_filter, "");
            inner.reopen_closed_tab();
            assert_eq!(inner.active_tab().saved_filter, "item_000");
        }
        t.pump_until("the reopened tab", |inner| {
            inner.active_tab().committed.is_some() && rows(inner) == 10 && refresh_is_over(inner)
        });
    }

    #[test]
    fn bl087_sorting_the_recycle_bin_leaves_the_default_for_folders() {
        let t = RefreshTestApp::new("bin-sort", 1);
        let mut inner = t.app.state.borrow_mut();
        let by_type = SortSpec {
            column: SortColumn::Type,
            direction: default_direction_for_column(SortColumn::Type),
        };
        let before = inner.settings.default_sort;
        assert_ne!(before, by_type);
        // Only the location matters here. The user's real Recycle Bin is not read.
        inner.tabs[0].committed.as_mut().unwrap().location = Location::RecycleBin;
        inner.tabs[0].logical_location = Location::RecycleBin;
        inner.execute_command(Command::SortBy(SortColumn::Type));
        assert_eq!(shown(&inner).sort, by_type);
        assert_eq!(inner.settings.default_sort, before);
        inner.set_sort_direction(by_type.direction.flipped());
        assert_eq!(shown(&inner).sort.direction, by_type.direction.flipped());
        assert_eq!(inner.settings.default_sort, before);
        assert!(!inner.dirty_settings.default_sort);

        let folder = Location::FsPath(t.work_path());
        inner.tabs[0].committed.as_mut().unwrap().location = folder.clone();
        inner.tabs[0].logical_location = folder;
        inner.execute_command(Command::SortBy(SortColumn::Size));
        assert_eq!(inner.settings.default_sort.column, SortColumn::Size);
    }

    #[test]
    fn bl087_a_slow_background_tab_says_that_it_is_loading() {
        let t = RefreshTestApp::new("slow-tab", 1);
        let mut inner = t.app.state.borrow_mut();
        let slow = t.root.join("slow");
        std::fs::create_dir(&slow).unwrap();
        let slow = Location::FsPath(WidePath::from_os_str(slow.as_os_str()));
        inner.fake_target = Some(slow.clone());
        inner.fake_mode = Some(FakeMode::SlowMs(120_000));
        inner.open_tab(slow, false);
        inner.switch_to_tab(1);
        drop(inner);
        flush_win_sync(&t.app.state);
        t.pump_until("the loading state", |inner| {
            let pending = inner.active_tab().pending.as_ref();
            pending.expect("still loading").show_overlay
        });
    }

    fn set_test_attributes(path: &std::path::Path, attributes: u32) {
        use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW};
        let wide = WidePath::from_os_str(path.as_os_str());
        let text: Vec<u16> = wide.as_slice().iter().copied().chain(Some(0)).collect();
        unsafe { SetFileAttributesW(PCWSTR(text.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(attributes)) }
            .unwrap();
    }

    #[test]
    fn a_refresh_of_an_unchanged_folder_updates_rows_made_for_other_settings() {
        let t = RefreshTestApp::new("refresh-stale", 20);
        let by_size = SortSpec {
            column: SortColumn::Size,
            direction: SortDirection::Descending,
        };
        std::fs::write(t.work.join("item_big.txt"), vec![b'x'; 5000]).unwrap();
        std::fs::write(t.work.join("hidden.txt"), b"x").unwrap();
        set_test_attributes(&t.work.join("hidden.txt"), 0x2);
        t.app.state.borrow_mut().settings.show_hidden = true;
        t.app.state.borrow_mut().apply_visibility_to_all_tabs();
        t.app.state.borrow_mut().start_in_place_refresh(0, true);
        t.pump_until("all files", |inner| {
            rows(inner) == 22 && refresh_is_over(inner)
        });

        // Each change is left without its projection, as if that got lost or failed.
        for what in ["sort", "visibility", "filter"] {
            let want = {
                let mut inner = t.app.state.borrow_mut();
                let view = inner.tabs[0].committed.as_mut().unwrap();
                match what {
                    "sort" => view.sort = by_size,
                    "visibility" => view.show_hidden = false,
                    _ => view.filter_text = "item_0001".into(),
                }
                inner.execute_command(Command::Refresh);
                let view = shown(&inner);
                let filter = view.filter_text.clone();
                build_projection(&view.snapshot, &filter, view.show_hidden, view.sort).0
            };
            t.pump_until("the refresh", |inner| refresh_is_over(inner));
            assert!(
                shown(&t.app.state.borrow()).ordered_indices == want,
                "{what}"
            );
        }
    }

    #[test]
    fn hiding_protected_files_reaches_a_tab_in_the_background() {
        let t = RefreshTestApp::new("refresh-protected", 100);
        set_test_attributes(&t.work.join("item_0001.txt"), 0x2 | 0x4);
        let show = |protected: bool| {
            let mut inner = t.app.state.borrow_mut();
            inner.settings.show_protected_system = protected;
            inner.apply_visibility_to_all_tabs();
        };
        show(true);
        t.app.state.borrow_mut().start_in_place_refresh(0, true);
        t.pump_until("the protected file", |inner| {
            let view = shown(inner);
            refresh_is_over(inner)
                && rows(inner) == 100
                && view
                    .snapshot
                    .entries
                    .iter()
                    .any(|e| e.is_protected_system())
        });
        open_other_tab(&t, 1);
        show(false);
        t.app.state.borrow_mut().switch_to_tab(0);
        t.pump_until("the refresh", |inner| refresh_is_over(inner));
        assert_eq!(rows(&t.app.state.borrow()), 99);

        // The sorted rows kept for quick filtering must follow as well.
        show(true);
        t.pump_until("the protected file again", |inner| rows(inner) == 100);
        t.app.state.borrow_mut().apply_filter_text("item".into());
        show(false);
        t.pump_until("the filtered rows", |inner| rows(inner) == 99);
        t.app.state.borrow_mut().apply_filter_text(String::new());
        t.pump_until("the unfiltered rows", |inner| !inner.proj_pending);
        assert_eq!(rows(&t.app.state.borrow()), 99);
    }

    #[test]
    fn a_sort_lost_by_a_tab_switch_is_made_up_for() {
        let t = RefreshTestApp::new("refresh-lost-sort", 300);
        std::fs::write(t.work.join("zz_big.txt"), vec![b'x'; 5000]).unwrap();
        t.app.state.borrow_mut().start_in_place_refresh(0, true);
        t.pump_until("the big file", |inner| {
            rows(inner) == 301 && refresh_is_over(inner)
        });
        t.app
            .state
            .borrow_mut()
            .execute_command(Command::SortBy(SortColumn::Size));
        open_other_tab(&t, 1);
        t.app.state.borrow_mut().switch_to_tab(0);
        t.pump_until("the refresh", |inner| refresh_is_over(inner));
        let inner = t.app.state.borrow();
        let view = shown(&inner);
        assert_eq!(view.sort.column, SortColumn::Size);
        let (want, _) = build_projection(&view.snapshot, "", view.show_hidden, view.sort);
        assert!(view.ordered_indices == want);
    }

    #[test]
    fn refreshing_after_a_failed_filter_applies_it() {
        let t = RefreshTestApp::new("refresh-failed-filter", 100);
        {
            let mut inner = t.app.state.borrow_mut();
            let tab = &mut inner.tabs[0];
            tab.saved_filter = "item_0001".into();
            tab.committed.as_mut().unwrap().filter_text = "item_0001".into();
            let (tab_id, nav_gen, view_rev) = (tab.tab_id, tab.nav_gen, tab.view_rev);
            inner.handle_projection_failed(tab_id, nav_gen, view_rev);
            inner.execute_command(Command::Refresh);
        }
        t.pump_until("the refresh", |inner| refresh_is_over(inner));
        assert_eq!(rows(&t.app.state.borrow()), 1);
    }

    #[test]
    fn a_filter_typed_while_a_new_item_is_awaited_stays() {
        let t = RefreshTestApp::new("refresh-reveal-filter", 100);
        std::fs::write(t.work.join("zz_new.txt"), b"x").unwrap();
        let name: Vec<u16> = "zz_new.txt".encode_utf16().collect();
        {
            let mut inner = t.app.state.borrow_mut();
            inner.reveal_created_or_renamed(&t.work_path(), &name, "Created text file");
            inner.suppress_edit_change = true;
            set_window_text_str(inner.edit_filter, "item_0001");
            inner.suppress_edit_change = false;
            inner.apply_filter_text("item_0001".into());
            inner.execute_command(Command::Refresh);
        }
        t.pump_until("the refresh", |inner| refresh_is_over(inner));
        let inner = t.app.state.borrow();
        assert_eq!(get_window_text_string(inner.edit_filter), "item_0001");
        assert_eq!(inner.active_tab().saved_filter, "item_0001");
        assert_eq!(shown(&inner).filter_text, "item_0001");
        assert_eq!(rows(&inner), 1);
    }

    #[test]
    fn a_dropped_refresh_does_not_select_its_new_item_later() {
        let t = RefreshTestApp::new("refresh-reveal-late", 100);
        std::fs::write(t.work.join("zz_new.txt"), b"x").unwrap();
        let name: Vec<u16> = "zz_new.txt".encode_utf16().collect();
        t.app.state.borrow_mut().reveal_created_or_renamed(
            &t.work_path(),
            &name,
            "Created text file",
        );
        t.select(&["item_0007.txt"]);
        t.app.state.borrow_mut().begin_inline_rename();
        t.pump_until("the refresh to end", |inner| inner.refresh.is_none());
        t.app.cancel_inline_edit();
        t.pump_until("the new file", |inner| {
            rows(inner) == 101 && refresh_is_over(inner)
        });
        assert_eq!(
            shown(&t.app.state.borrow()).selected_keys,
            HashSet::from([key("item_0007.txt")])
        );
    }

    #[test]
    fn arriving_folder_sizes_do_not_hold_up_a_refresh() {
        let t = RefreshTestApp::new("refresh-sizes", 3000);
        std::fs::write(t.work.join("new.txt"), b"x").unwrap();
        let tab_id = t.app.state.borrow().active_tab().tab_id;
        t.app.state.borrow_mut().start_in_place_refresh(0, true);
        let mut sizes = 0;
        t.pump_until("the new file", |inner| {
            sizes += 1;
            let known = inner.folder_sizes.entry(tab_id).or_default();
            known.insert(key(&format!("folder_{sizes}")), 1);
            rows(inner) == 3001
        });
    }

    #[test]
    fn folder_sizes_that_become_known_during_a_refresh_are_sorted_by() {
        let t = RefreshTestApp::new("refresh-size-sort", 100);
        // A refresh for a change notice could hide that the sizes were missed.
        t.app.state.borrow_mut().watcher = None;
        std::fs::create_dir(t.work.join("folder_a")).unwrap();
        std::fs::create_dir(t.work.join("folder_b")).unwrap();
        {
            let mut inner = t.app.state.borrow_mut();
            inner.execute_command(Command::SortBy(SortColumn::Size));
            assert_eq!(shown(&inner).sort.direction, SortDirection::Descending);
            inner.start_in_place_refresh(0, true);
        }
        t.pump_until("the folders", |inner| {
            rows(inner) == 102 && refresh_is_over(inner)
        });
        std::fs::write(t.work.join("new.txt"), b"x").unwrap();
        {
            let mut inner = t.app.state.borrow_mut();
            // One size is known already, so that the end of the calculation is the only sign that
            // the order is out of date.
            let tab_id = inner.active_tab().tab_id;
            let known = inner.folder_sizes.entry(tab_id).or_default();
            known.insert(key("folder_a"), 10);
            inner.start_in_place_refresh(0, true);
            t.handle_results_until("the folder to be read", &mut inner, |inner| {
                inner.refresh.as_ref().is_some_and(|r| r.projection > 0)
            });
            // The list is being sorted, or the result has not been handled yet. Now the
            // calculation ends.
            assert_eq!(rows(&inner), 102);
            let nav_gen = inner.active_tab().nav_gen;
            inner
                .jobs
                .request_folder_sizes(tab_id, nav_gen, t.work_path(), Vec::new());
            let known = inner.folder_sizes.entry(tab_id).or_default();
            known.insert(key("folder_b"), 20);
            inner.handle_job_event(JobEvent::FolderSizesDone { tab_id, nav_gen });
        }
        t.pump_until("the new file", |inner| rows(inner) == 103);
        let first = |inner: &WindowInner| {
            let view = shown(inner);
            view.snapshot.entry_key(view.entry_index_at_row(0).unwrap())
        };
        assert_eq!(first(&t.app.state.borrow()), key("folder_b"));

        // Sizes known since the rows were made count as well.
        {
            let mut inner = t.app.state.borrow_mut();
            let tab_id = inner.active_tab().tab_id;
            let known = inner.folder_sizes.get_mut(&tab_id).unwrap();
            known.insert(key("folder_a"), 30);
            inner.execute_command(Command::Refresh);
        }
        t.pump_until("the refresh", |inner| refresh_is_over(inner));
        assert_eq!(first(&t.app.state.borrow()), key("folder_a"));
    }

    #[test]
    fn cancelling_a_refresh_keeps_a_change_that_came_in_meanwhile() {
        let t = RefreshTestApp::new("refresh-cancel", 100);
        // Only the notice below may start the refresh that is expected.
        t.app.state.borrow_mut().watcher = None;
        std::fs::write(t.work.join("new.txt"), b"x").unwrap();
        {
            let mut inner = t.app.state.borrow_mut();
            inner.start_in_place_refresh(0, false);
            inner.handle_watcher_dirty(&t.work_path());
            inner.execute_command(Command::CancelPending);
        }
        t.pump_until("the new file", |inner| {
            rows(inner) == 101 && refresh_is_over(inner)
        });
    }

    #[test]
    fn transferred_files_are_shown_over_search_results() {
        // The second file is among the search results as well.
        for name in ["copied.txt", "item_0003.txt"] {
            let t = RefreshTestApp::new("reveal-search", 100);
            {
                let mut inner = t.app.state.borrow_mut();
                inner.settings.search_use_everything_index = false;
                inner.active_tab_mut().search_subfolders = true;
                inner.suppress_edit_change = true;
                set_window_text_str(inner.edit_filter, "item_000");
                inner.suppress_edit_change = false;
                inner.apply_filter_text("item_000".into());
            }
            t.pump_until("the search results", |inner| {
                let tab = inner.active_tab();
                tab.is_showing_search_results() && !tab.search_in_progress && rows(inner) == 10
            });
            flush_win_sync(&t.app.state);
            std::fs::write(t.work.join("copied.txt"), b"x").unwrap();
            t.app
                .state
                .borrow_mut()
                .reveal_transfer_targets(t.work_path(), vec![key(name)]);
            flush_win_sync(&t.app.state);
            t.pump_until("the folder", |inner| {
                refresh_is_over(inner) && !inner.active_tab().is_showing_search_results()
            });
            let inner = t.app.state.borrow();
            assert_eq!(get_window_text_string(inner.edit_filter), "");
            assert_eq!(rows(&inner), 101);
            assert_eq!(shown(&inner).selected_keys, HashSet::from([key(name)]));
            assert!(
                inner.active_tab().saved_base_view.is_none(),
                "the list from before the search must not come back"
            );
        }
    }

    #[test]
    fn rows_sorted_by_forgotten_folder_sizes_are_sorted_again() {
        let t = RefreshTestApp::new("refresh-forgotten-sizes", 5);
        std::fs::create_dir(t.work.join("folder_a")).unwrap();
        std::fs::create_dir(t.work.join("folder_b")).unwrap();
        let other = t.root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let other = Location::FsPath(WidePath::from_os_str(other.as_os_str()));
        let first = |inner: &WindowInner| {
            let view = shown(inner);
            view.snapshot
                .entry_key(view.entry_index_at_row(0).expect("a row"))
        };
        {
            let mut inner = t.app.state.borrow_mut();
            inner.execute_command(Command::SortBy(SortColumn::Size));
            inner.start_in_place_refresh(0, true);
        }
        t.pump_until("the folders", |inner| {
            rows(inner) == 7 && refresh_is_over(inner)
        });
        assert_eq!(first(&t.app.state.borrow()), key("folder_a"));
        for fails in [false, true] {
            {
                let mut inner = t.app.state.borrow_mut();
                let tab_id = inner.active_tab().tab_id;
                let known = inner.folder_sizes.entry(tab_id).or_default();
                known.insert(key("folder_a"), 10);
                known.insert(key("folder_b"), 20);
                inner.request_tab_projection(0);
            }
            t.pump_until("the order by known sizes", |inner| {
                first(inner) == key("folder_b")
            });
            {
                // The sizes are forgotten as soon as another folder is about to open.
                let mut inner = t.app.state.borrow_mut();
                inner.start_navigation(0, other.clone(), None, None);
                if fails {
                    let tab = inner.active_tab();
                    let failure = ReadEvent::Failure {
                        tab_id: tab.tab_id,
                        nav_gen: tab.nav_gen,
                        title: "Access denied".to_string(),
                        detail: String::new(),
                    };
                    inner.handle_job_event(JobEvent::Read(failure));
                } else {
                    inner.execute_command(Command::CancelPending);
                }
                // The rows cached for quick filtering are in the old order too.
                inner.apply_filter_text("folder".into());
            }
            t.pump_until("the filtered rows", |inner| rows(inner) == 2);
            assert_eq!(first(&t.app.state.borrow()), key("folder_a"), "{fails}");
            {
                let mut inner = t.app.state.borrow_mut();
                inner.apply_filter_text(String::new());
            }
            t.pump_until("all rows", |inner| rows(inner) == 7);
            assert_eq!(first(&t.app.state.borrow()), key("folder_a"), "{fails}");
        }
    }

    #[test]
    fn refreshing_after_a_cancelled_navigation_drops_the_order_by_folder_sizes() {
        let t = RefreshTestApp::new("refresh-size-cancel", 5);
        std::fs::create_dir(t.work.join("folder_a")).unwrap();
        std::fs::create_dir(t.work.join("folder_b")).unwrap();
        let other = t.root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let other = Location::FsPath(WidePath::from_os_str(other.as_os_str()));
        let first = |inner: &WindowInner| {
            let view = shown(inner);
            view.snapshot
                .entry_key(view.entry_index_at_row(0).expect("a row"))
        };
        {
            let mut inner = t.app.state.borrow_mut();
            inner.execute_command(Command::SortBy(SortColumn::Size));
            inner.start_in_place_refresh(0, true);
        }
        t.pump_until("the folders", |inner| {
            rows(inner) == 7 && refresh_is_over(inner)
        });
        {
            let mut inner = t.app.state.borrow_mut();
            let tab_id = inner.active_tab().tab_id;
            let known = inner.folder_sizes.entry(tab_id).or_default();
            known.insert(key("folder_a"), 10);
            known.insert(key("folder_b"), 20);
            inner.request_tab_projection(0);
        }
        t.pump_until("the order by known sizes", |inner| {
            first(inner) == key("folder_b")
        });
        {
            let mut inner = t.app.state.borrow_mut();
            inner.start_navigation(0, other, None, None);
            inner.execute_command(Command::CancelPending);
            inner.execute_command(Command::Refresh);
        }
        t.pump_until("the refresh", |inner| refresh_is_over(inner));
        assert_eq!(first(&t.app.state.borrow()), key("folder_a"));
    }

    #[test]
    fn toggling_hidden_files_in_one_tab_keeps_the_selection_of_another() {
        let t = RefreshTestApp::new("select-tabs", 100);
        t.select(&["item_0050.txt"]);
        open_other_tab(&t, 20);
        t.select(&["other_03.txt"]);
        t.app
            .state
            .borrow_mut()
            .execute_command(Command::ToggleHidden);
        flush_win_sync(&t.app.state);
        t.app.state.borrow_mut().switch_to_tab(0);
        flush_win_sync(&t.app.state);
        t.pump_until("the refresh", |inner| refresh_is_over(inner));
        let inner = t.app.state.borrow();
        assert_eq!(
            shown(&inner).selected_keys,
            HashSet::from([key("item_0050.txt")])
        );
        assert_eq!(shown(&inner).focused_key, Some(key("item_0050.txt")));
    }

    #[test]
    fn leaving_search_results_brings_back_the_selection_of_the_folder() {
        let t = RefreshTestApp::new("select-search", 100);
        t.select(&["item_0050.txt"]);
        {
            let mut inner = t.app.state.borrow_mut();
            inner.settings.search_use_everything_index = false;
            inner.active_tab_mut().search_subfolders = true;
            inner.apply_filter_text("item_002".into());
        }
        t.pump_until("the search results", |inner| {
            let tab = inner.active_tab();
            tab.is_showing_search_results() && !tab.search_in_progress && rows(inner) == 10
        });
        flush_win_sync(&t.app.state);
        t.select(&["item_0023.txt"]);
        {
            let mut inner = t.app.state.borrow_mut();
            // With another sort, the folder's rows have to be made again.
            inner.execute_command(Command::SortBy(SortColumn::Size));
            inner.apply_filter_text(String::new());
            assert!(
                inner.pending_sync.lv_sync.is_some(),
                "the list control still shows the search results"
            );
            inner.execute_command(Command::ToggleHidden);
        }
        flush_win_sync(&t.app.state);
        t.pump_until("the folder", |inner| {
            rows(inner) == 100 && refresh_is_over(inner)
        });
        assert_eq!(
            shown(&t.app.state.borrow()).selected_keys,
            HashSet::from([key("item_0050.txt")])
        );
    }

    #[test]
    fn swapping_a_listing_moves_focus_and_position_off_deleted_items() {
        let mut view = make_test_view(r"C:\Work", 10, 0);
        let mut newer = DirSnapshot::new(Arc::clone(&view.snapshot.parent));
        for i in (0..10).filter(|i| ![3, 6].contains(i)) {
            let name = view.snapshot.name_slice(i).to_vec();
            let mut record = view.snapshot.entries[i];
            record.name_offset = newer.name_arena.len() as u32;
            newer.name_arena.extend_from_slice(&name);
            newer.entries.push(record);
        }
        newer.is_complete = true;
        let (ordered, stats) = build_projection(&newer, "", true, SortSpec::default());
        assert!(!same_listing(&view.snapshot, &newer));
        assert!(same_listing(&newer, &newer.clone()));
        view.focused_key = Some(key("item_0006.txt"));
        view.top_anchor_key = Some(key("item_0003.txt"));
        let newer = Arc::new(newer);
        swap_listing(&mut view, Arc::clone(&newer), ordered, stats);
        assert_eq!(view.top_anchor_key, Some(key("item_0004.txt")));
        assert_eq!(view.focused_key, Some(key("item_0008.txt")));

        let empty = Arc::new(new_snapshot_for(&view.location));
        swap_listing(&mut view, empty, Vec::new(), ProjectionStats::default());
        assert_eq!((&view.focused_key, &view.top_anchor_key), (&None, &None));
    }

    #[test]
    fn deleted_items_do_not_stay_selected() {
        let t = RefreshTestApp::new("refresh-deleted", 100);
        t.select(&["item_0050.txt", "item_0051.txt"]);
        std::fs::remove_file(t.work.join("item_0051.txt")).unwrap();
        t.app.state.borrow_mut().start_in_place_refresh(0, true);
        t.pump_until("the refresh", |inner| {
            shown(inner).ordered_indices.len() == 99 && refresh_is_over(inner)
        });
        assert_eq!(
            shown(&t.app.state.borrow()).selected_keys,
            HashSet::from([key("item_0050.txt")])
        );
    }

    #[test]
    fn a_large_folder_opens_at_the_top() {
        let t = RefreshTestApp::new("open-top", 0);
        let numbers = t.root.join("numbers");
        std::fs::create_dir_all(&numbers).unwrap();
        // On disk 10.txt comes first. Sorted by name, 2.txt does.
        for i in 2..400 {
            std::fs::write(numbers.join(format!("{i}.txt")), b"x").unwrap();
        }
        let target = Location::FsPath(WidePath::from_os_str(numbers.as_os_str()));
        t.app
            .state
            .borrow_mut()
            .start_navigation(0, target, None, None);
        t.pump_until("the folder", |inner| {
            refresh_is_over(inner) && shown(inner).ordered_indices.len() == 398
        });
        let inner = t.app.state.borrow();
        assert_eq!(inner.listview.top_visible_row(), 0);
        assert_eq!(shown(&inner).focused_key, Some(key("2.txt")));
    }

    /// Starts a rename of `old` and types `new`, without leaving the editor.
    fn type_rename(t: &RefreshTestApp, old: &str, new: &str) {
        t.select(&[old]);
        t.app.state.borrow_mut().begin_inline_rename();
        flush_win_sync(&t.app.state);
        let inner = t.app.state.borrow();
        assert!(inner.inline_mode.is_some());
        set_window_text_str(inner.edit_inline, new);
    }

    #[test]
    fn switching_tabs_finishes_a_rename_in_its_own_tab() {
        let t = RefreshTestApp::new("rename-tab", 3);
        let other = t.root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let other_loc = Location::FsPath(WidePath::from_os_str(other.as_os_str()));
        t.app.state.borrow_mut().open_tab(other_loc.clone(), false);

        type_rename(&t, "item_0001.txt", "renamed.txt");
        t.app
            .state
            .borrow_mut()
            .execute_command(Command::SelectTabIndex(1));
        flush_win_sync(&t.app.state);
        assert!(t.work.join("renamed.txt").is_file());
        t.pump_until("the other tab", |inner| {
            assert_eq!(inner.active_tab, 1);
            assert_eq!(*inner.active_tab().visible_location(), other_loc);
            assert!(inner.inline_mode.is_none());
            inner.active_tab().committed.is_some() && refresh_is_over(inner)
        });
        t.app.state.borrow_mut().switch_to_tab(0);
        t.pump_until("the renamed item", |inner| {
            refresh_is_over(inner)
                && shown(inner).selected_keys == HashSet::from([key("renamed.txt")])
        });

        // A name that cannot be used keeps the tab and the editor, and says why.
        type_rename(&t, "renamed.txt", "bad|name.txt");
        {
            let mut inner = t.app.state.borrow_mut();
            inner.execute_command(Command::SelectTabIndex(1));
            assert_eq!(inner.active_tab, 0);
            assert!(inner.inline_mode.is_some());
            assert!(matches!(
                inner.deferred_ui.take(),
                Some(DeferredUiAction::MessageError { .. })
            ));
            inner.close_other_tabs(1);
            inner.deferred_ui = None;
            assert_eq!(inner.tabs.len(), 2);
        }
        t.app.cancel_inline_edit();
        assert!(t.work.join("renamed.txt").is_file());
    }

    #[test]
    fn cycling_regions_finishes_a_rename() {
        let t = RefreshTestApp::new("rename-region", 3);
        type_rename(&t, "item_0001.txt", "renamed.txt");
        t.app
            .state
            .borrow_mut()
            .execute_command(Command::CycleRegion(false));
        flush_win_sync(&t.app.state);
        assert!(t.work.join("renamed.txt").is_file());
        let inner = t.app.state.borrow();
        assert!(inner.inline_mode.is_none());
        assert!(!is_hwnd_visible(inner.edit_inline));
        assert_eq!(unsafe { GetFocus() }, inner.treeview.hwnd);
    }

    #[test]
    fn an_elevated_move_retries_only_the_denied_items() {
        let t = RefreshTestApp::new("elevated-move", 1);
        let dest = t.root.join("dest");
        std::fs::create_dir(&dest).unwrap();
        std::fs::create_dir(t.work.join("busy")).unwrap();
        // Windows denies access when a folder that holds an open file is moved.
        let _open = std::fs::File::create(t.work.join("busy").join("open.txt")).unwrap();
        let sources: Vec<WidePath> = ["item_0000.txt", "missing.txt", "busy"]
            .iter()
            .map(|n| WidePath::from_os_str(t.work.join(n).as_os_str()))
            .collect();
        let dest = WidePath::from_os_str(dest.as_os_str());
        let mut inner = t.app.state.borrow_mut();
        let ops = inner.ensure_ops_sta();
        let op_id = ops
            .submit(
                WriteVerb::Move,
                sources.clone(),
                Some(dest.clone()),
                false,
                HWND::default(),
            )
            .unwrap();
        inner.pending_op_meta.insert(
            op_id,
            PendingOpMeta {
                sources: sources.clone(),
                dest: Some(dest),
                suppress_undo: false,
                undo_transition: None,
                kept_selection: None,
            },
        );
        let deadline = Instant::now() + 3 * REFRESH_WAIT_MAX;
        while ops.is_busy() {
            assert!(Instant::now() < deadline, "the move did not finish");
            std::thread::sleep(Duration::from_millis(5));
        }
        inner.handle_ops_done();
        // Taken here, so that no dialog opens.
        let Some(DeferredUiAction::ConfirmElevatedRetry { sources: retry, .. }) =
            inner.deferred_ui.take()
        else {
            panic!("no elevated retry was offered");
        };
        assert_eq!(retry, sources[2..]);
    }

    #[test]
    fn only_items_that_were_denied_access_are_retried() {
        let outcome = |source: &str, status| ItemOutcome {
            source: source.to_string(),
            destination: None,
            status,
        };
        let sources: Vec<WidePath> = ["plain", "skipped", "hresult", "done", "shell", "twice"]
            .iter()
            .chain(&["cancelled", "missing", "refused", "unknown", "unreported"])
            .map(|n| WidePath::from_str_lossless(&format!(r"C:\A\{n}")))
            .collect();
        // Not in the order of the sources, and spelled as the shell may spell them.
        let outcomes = [
            outcome(r"C:\A\done", ItemStatus::Completed),
            outcome(r"c:\a\SHELL", ItemStatus::Failed(0x8027_0021u32 as i32)),
            outcome(r"C:\A\refused", ItemStatus::Failed(50)),
            outcome(r"C:\A\missing", ItemStatus::Failed(2)),
            outcome(r"C:\A\hresult", ItemStatus::Failed(0x8007_0005u32 as i32)),
            outcome(r"C:\A\twice", ItemStatus::Failed(5)),
            outcome(r"C:\A\twice", ItemStatus::Skipped),
            outcome(r"C:\A\cancelled", ItemStatus::Cancelled),
            // Every item of an operation that panicked.
            outcome(r"C:\A\unknown", ItemStatus::Unknown),
            outcome(r"C:\A\plain", ItemStatus::Failed(5)),
            outcome(r"C:\A\skipped", ItemStatus::Skipped),
        ];
        let retried: Vec<String> = access_denied_sources(&sources, &outcomes)
            .iter()
            .map(|p| p.display_name())
            .collect();
        assert_eq!(retried, ["plain", "hresult", "shell"]);

        // The first error is shown only when it is about the denied items.
        assert_eq!(
            elevated_retry_detail(1, 0, Some("Zugriff verweigert")),
            "Zugriff verweigert"
        );
        let detail = elevated_retry_detail(1, 2, Some("Source item not found: x"));
        assert!(!detail.contains("not found"));
        assert!(detail.contains("2 other item(s)"));
    }

    #[test]
    fn a_right_click_in_the_tree_keeps_the_file_selection() {
        let t = RefreshTestApp::new("tree-right-click", 5);
        t.select(&["item_0001.txt", "item_0003.txt"]);
        // The tree sends a plain NMHDR. The rest stands for the memory behind it.
        let notification = NMITEMACTIVATE {
            hdr: NMHDR {
                hwndFrom: t.app.state.borrow().treeview.hwnd,
                idFrom: IDC_TREEVIEW,
                code: NM_RCLICK,
            },
            ptAction: POINT { x: 5, y: 5000 },
            ..Default::default()
        };
        unsafe {
            SendMessageW(
                t.app.hwnd(),
                WM_NOTIFY,
                Some(WPARAM(IDC_TREEVIEW)),
                Some(LPARAM(&notification as *const _ as isize)),
            );
        }
        let inner = t.app.state.borrow();
        assert_eq!(
            shown(&inner).selected_keys,
            HashSet::from([key("item_0001.txt"), key("item_0003.txt")])
        );
    }

    #[test]
    fn run_actions_offer_non_elevated_run_only_for_runnable_files() {
        let ids = |name: &str| -> Vec<u32> {
            let mut items = Vec::new();
            append_run_actions(&mut items, &WidePath::from_str_lossless(name));
            items
                .iter()
                .filter_map(|entry| match entry {
                    PopupMenuEntry::Item(item) => Some(item.id),
                    PopupMenuEntry::Separator | PopupMenuEntry::Submenu(_) => None,
                })
                .collect()
        };
        for name in [r"C:\W\a.bat", r"C:\W\a.CMD", r"C:\W\a.exe"] {
            assert_eq!(ids(name), vec![IDM_CMD_RUN, IDM_CMD_RUN_AS_ADMIN], "{name}");
        }
        assert_eq!(ids(r"C:\W\a.ps1"), vec![IDM_CMD_RUN_AS_ADMIN]);
        assert!(ids(r"C:\W\a.txt").is_empty());
    }

    #[test]
    fn tree_folder_actions_include_terminal_copy_explorer_and_optional_companions() {
        let mut without_companions = Vec::new();
        append_tree_folder_actions(&mut without_companions, false, None, false, None);
        let ids_without: Vec<u32> = without_companions
            .iter()
            .filter_map(|entry| match entry {
                PopupMenuEntry::Item(item) => Some(item.id),
                PopupMenuEntry::Separator | PopupMenuEntry::Submenu(_) => None,
            })
            .collect();
        assert_eq!(
            ids_without,
            vec![
                IDM_TREE_OPEN_TERMINAL,
                IDM_TREE_COPY_PATH,
                IDM_TREE_SHOW_EXPLORER,
                IDM_TREE_PROPS,
            ]
        );

        let mut with_companions = Vec::new();
        append_tree_folder_actions(&mut with_companions, true, None, true, None);
        let ids_with: Vec<u32> = with_companions
            .iter()
            .filter_map(|entry| match entry {
                PopupMenuEntry::Item(item) => Some(item.id),
                PopupMenuEntry::Separator | PopupMenuEntry::Submenu(_) => None,
            })
            .collect();
        assert_eq!(
            ids_with,
            vec![
                IDM_TREE_LIGHTFRAME,
                IDM_TREE_EVERYTHING,
                IDM_TREE_OPEN_TERMINAL,
                IDM_TREE_COPY_PATH,
                IDM_TREE_SHOW_EXPLORER,
                IDM_TREE_PROPS,
            ]
        );
    }

    #[test]
    fn compute_inline_rename_rect_centers_vertically_and_clamps_to_bounds() {
        let dpi_96 = DpiMetrics::from_dpi(96, false, false);
        let list_rect = RECT {
            left: 217,
            top: 131,
            right: 1000,
            bottom: 500,
        };
        let cell_rc = RECT {
            left: 22,
            top: 280,
            right: 320,
            bottom: 312, // 32px row
        };
        let rc = compute_inline_rename_rect(
            list_rect,
            cell_rc,
            19,
            1,
            26,
            FolderViewMode::Detailed,
            &dpi_96,
        );
        // edit_h = 19 + 2 + 2 = 23; centered in 32px row -> offset (32-23)/2 = 4px
        assert_eq!(rc.bottom - rc.top, 23);
        assert_eq!(rc.top, 131 + 280 + 4);
        assert_eq!(rc.left, 217 + 22);
        assert_eq!(rc.right - rc.left, 298);

        // Compact 24px row clamps edit_h to cell_h = 24
        let compact_rc = compute_inline_rename_rect(
            list_rect,
            RECT {
                left: 22,
                top: 100,
                right: 200,
                bottom: 124,
            },
            19,
            1,
            26,
            FolderViewMode::Detailed,
            &dpi_96,
        );
        assert_eq!(compact_rc.bottom - compact_rc.top, 23);
        assert_eq!(compact_rc.top, 131 + 100);

        // Touch 44px row centers nicely
        let touch_rc = compute_inline_rename_rect(
            list_rect,
            RECT {
                left: 22,
                top: 100,
                right: 200,
                bottom: 144,
            },
            19,
            1,
            26,
            FolderViewMode::Detailed,
            &dpi_96,
        );
        assert_eq!(touch_rc.bottom - touch_rc.top, 23);
        assert_eq!(touch_rc.top, 131 + 100 + 10);

        // Header clamping in Details mode (row scrolled partially under header)
        let clamped_top = compute_inline_rename_rect(
            list_rect,
            RECT {
                left: 22,
                top: 10,
                right: 200,
                bottom: 42,
            },
            19,
            1,
            26,
            FolderViewMode::Detailed,
            &dpi_96,
        );
        assert_eq!(clamped_top.top, 131 + 26);

        // Thumbnails mode aligns top directly to label top (not vertically centered)
        let thumb_rc = compute_inline_rename_rect(
            list_rect,
            RECT {
                left: 40,
                top: 150,
                right: 160,
                bottom: 190,
            },
            19,
            1,
            26,
            FolderViewMode::Thumbnails,
            &dpi_96,
        );
        assert_eq!(thumb_rc.top, 131 + 150);
    }

    #[test]
    fn click_rename_state_machine_gates_and_cancels_correctly() {
        let k1 = EntryKey::from_slice(&"msys64".encode_utf16().collect::<Vec<u16>>());
        // Sole selected label click with list focus -> arms
        assert_eq!(
            evaluate_click_rename_arm(
                Some((9, k1.clone(), true)),
                1,
                true,
                true,
                true,
                true,
                false,
                false,
                false,
            ),
            Some((9, k1.clone()))
        );
        // Unselected item -> does not arm
        assert_eq!(
            evaluate_click_rename_arm(
                Some((9, k1.clone(), true)),
                1,
                false,
                true,
                true,
                true,
                false,
                false,
                false,
            ),
            None
        );
        // Multi-selected -> does not arm
        assert_eq!(
            evaluate_click_rename_arm(
                Some((9, k1.clone(), true)),
                2,
                true,
                true,
                true,
                true,
                false,
                false,
                false,
            ),
            None
        );
        // Modifier held -> does not arm
        assert_eq!(
            evaluate_click_rename_arm(
                Some((9, k1.clone(), true)),
                1,
                true,
                true,
                true,
                true,
                false,
                false,
                true,
            ),
            None
        );
        // Click outside label -> does not arm
        assert_eq!(
            evaluate_click_rename_arm(
                Some((9, k1.clone(), false)),
                1,
                true,
                true,
                true,
                true,
                false,
                false,
                false,
            ),
            None
        );

        let pending = PendingClickRename {
            row: 9,
            key: k1,
            down_pt: POINT { x: 40, y: 315 },
            armed: false,
        };
        assert!(should_arm_click_rename_on_nm_click(
            &pending,
            9,
            POINT { x: 42, y: 316 },
            4,
            4,
            true,
            1,
            true,
        ));
        // Drag distance exceeded -> reject
        assert!(!should_arm_click_rename_on_nm_click(
            &pending,
            9,
            POINT { x: 60, y: 315 },
            4,
            4,
            true,
            1,
            true,
        ));
        // Wrong item -> reject
        assert!(!should_arm_click_rename_on_nm_click(
            &pending,
            8,
            POINT { x: 40, y: 315 },
            4,
            4,
            true,
            1,
            true,
        ));
    }

    #[test]
    fn live_inline_edit_metrics_and_subitem_hittest_alignment() {
        use std::sync::Once;
        use windows::Win32::UI::Controls::{
            ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_FMT,
            LVCF_SUBITEM, LVCF_TEXT, LVCF_WIDTH, LVCFMT_LEFT, LVCOLUMNW, LVM_INSERTCOLUMNW,
            LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMCOUNT, LVN_GETDISPINFOW, LVS_EX_FULLROWSELECT,
            LVS_OWNERDATA, LVS_REPORT, NMLVDISPINFOW, WC_LISTVIEWW,
        };
        use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, MoveWindow, WS_POPUP};

        unsafe extern "system" fn test_host_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            if msg == WM_NOTIFY {
                let nm = unsafe { &*(lparam.0 as *const NMHDR) };
                if nm.code == LVN_GETDISPINFOW {
                    let disp = unsafe { &mut *(lparam.0 as *mut NMLVDISPINFOW) };
                    if disp.item.iSubItem == 0 && !disp.item.pszText.is_null() {
                        let txt: Vec<u16> = "msys64\0".encode_utf16().collect();
                        let max_c = disp.item.cchTextMax.max(0) as usize;
                        let n = txt.len().min(max_c);
                        if n > 0 {
                            unsafe {
                                std::ptr::copy_nonoverlapping(txt.as_ptr(), disp.item.pszText.0, n);
                            }
                        }
                    }
                    return LRESULT(0);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }

        static INIT: Once = Once::new();
        let cls: Vec<u16> = "LcInlineAlignTestHost\0".encode_utf16().collect();
        let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).unwrap().into() };
        INIT.call_once(|| {
            let icc = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            unsafe {
                let _ = InitCommonControlsEx(&icc);
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(test_host_proc),
                    hInstance: hinst,
                    lpszClassName: PCWSTR(cls.as_ptr()),
                    ..Default::default()
                };
                RegisterClassExW(&wc);
            }
        });

        let parent = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(cls.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                500,
                300,
                None,
                None,
                Some(hinst),
                None,
            )
            .expect("host")
        };

        let lv_cls: Vec<u16> = unsafe { WC_LISTVIEWW.as_wide() }
            .iter()
            .copied()
            .chain(Some(0))
            .collect();
        let lv = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(lv_cls.as_ptr()),
                PCWSTR::null(),
                WS_CHILD
                    | WS_VISIBLE
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                        LVS_REPORT | LVS_OWNERDATA,
                    ),
                0,
                0,
                500,
                300,
                Some(parent),
                None,
                Some(hinst),
                None,
            )
            .expect("lv")
        };
        unsafe {
            let ex = LVS_EX_FULLROWSELECT;
            SendMessageW(
                lv,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(ex as usize)),
                Some(LPARAM(ex as isize)),
            );
            let mut col_t: Vec<u16> = "Name\0".encode_utf16().collect();
            let col = LVCOLUMNW {
                mask: LVCF_FMT | LVCF_WIDTH | LVCF_TEXT | LVCF_SUBITEM,
                fmt: LVCFMT_LEFT,
                cx: 260,
                pszText: PWSTR(col_t.as_mut_ptr()),
                iSubItem: 0,
                ..Default::default()
            };
            SendMessageW(
                lv,
                LVM_INSERTCOLUMNW,
                Some(WPARAM(0)),
                Some(LPARAM(&col as *const _ as isize)),
            );
            SendMessageW(lv, LVM_SETITEMCOUNT, Some(WPARAM(1)), Some(LPARAM(0)));
        }

        let theme = ThemeResources::new(Palette::light(), 96);
        let edit = create_inline_edit(parent, hinst, 9001);
        configure_inline_edit_metrics(edit, theme.font_body);

        let mut cell_rc = RECT {
            top: 0,
            left: LVIR_LABEL as i32,
            ..Default::default()
        };
        let got_rc = unsafe {
            SendMessageW(
                lv,
                LVM_GETSUBITEMRECT,
                Some(WPARAM(0)),
                Some(LPARAM(&mut cell_rc as *mut _ as isize)),
            )
            .0 != 0
        };
        assert!(got_rc);

        let dpi = DpiMetrics::from_dpi(96, false, false);
        let text_h = measure_font_height(edit, theme.font_body);
        let border_y = unsafe { GetSystemMetrics(SM_CYBORDER) }.max(1);
        let target_rc = compute_inline_rename_rect(
            RECT {
                left: 0,
                top: 0,
                right: 500,
                bottom: 300,
            },
            cell_rc,
            text_h,
            border_y,
            24,
            FolderViewMode::Detailed,
            &dpi,
        );
        let txt_w: Vec<u16> = "msys64\0".encode_utf16().collect();
        unsafe {
            let _ = SetWindowTextW(edit, PCWSTR(txt_w.as_ptr()));
            let _ = MoveWindow(
                edit,
                target_rc.left,
                target_rc.top,
                target_rc.right - target_rc.left,
                target_rc.bottom - target_rc.top,
                false,
            );
        }
        let char0 = unsafe { SendMessageW(edit, EM_POSFROMCHAR_MSG, Some(WPARAM(0)), None).0 };
        let char0_x = (char0 & 0xFFFF) as i16 as i32;
        assert_eq!(
            char0_x, 2,
            "char 0 should sit at 2px inside client rect (3px from border)"
        );

        // Verify LVM_SUBITEMHITTEST on text label sets LVHT_ONITEMLABEL
        let mut ht = LVHITTESTINFO {
            pt: POINT {
                x: cell_rc.left + 8,
                y: (cell_rc.top + cell_rc.bottom) / 2,
            },
            ..Default::default()
        };
        let hit_row = unsafe {
            SendMessageW(
                lv,
                LVM_SUBITEMHITTEST,
                None,
                Some(LPARAM(&mut ht as *mut _ as isize)),
            )
            .0
        };
        assert_eq!(hit_row, 0);
        assert_eq!(ht.iSubItem, 0);
        assert_ne!((ht.flags & LVHT_ONITEMLABEL).0, 0);

        unsafe {
            let _ = DestroyWindow(parent);
        }
    }

    #[test]
    fn deferred_shell_open_action_releases_refcell_borrow_before_execution() {
        let target = WidePath::from_str_lossless(r"C:\Videos\shot-1.mp4");
        let cell = RefCell::new(Some(DeferredUiAction::OpenFileViaShell(target.clone())));
        let taken = cell.borrow_mut().take();
        assert!(cell.try_borrow_mut().is_ok());
        match taken {
            Some(DeferredUiAction::OpenFileViaShell(p)) => assert_eq!(p, target),
            _ => panic!("expected OpenFileViaShell"),
        }
    }

    #[test]
    fn new_tab_opens_at_this_pc_root() {
        assert_eq!(new_tab_default_location(), Location::ThisPc);
    }

    #[test]
    fn live_listview_right_click_selection_sync_replaces_stale_selection() {
        use crate::model::entry::{DirSnapshot, EntryRecord, FILE_ATTR_DIRECTORY, RawBatch};
        use crate::model::sort::{SortColumn, SortDirection, SortSpec};
        use crate::model::tab::CommittedView;
        use crate::ui::listview::build_selection_only_plan;
        use windows::Win32::UI::Controls::{
            LVIF_STATE, LVM_GETITEMRECT, LVM_SETITEMCOUNT, LVS_OWNERDATA, LVS_REPORT,
            LVS_SHOWSELALWAYS, WC_LISTVIEWW,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, MoveWindow, WS_CHILD, WS_POPUP, WS_VISIBLE,
        };

        let hinst: HINSTANCE =
            unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
        let host_cls: Vec<u16> = "STATIC\0".encode_utf16().collect();
        let parent = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(host_cls.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                -2000,
                -2000,
                600,
                400,
                None,
                None,
                Some(hinst),
                None,
            )
            .expect("host")
        };
        let lv_cls: Vec<u16> = unsafe { WC_LISTVIEWW.as_wide() }
            .iter()
            .copied()
            .chain(Some(0))
            .collect();
        let lv = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(lv_cls.as_ptr()),
                PCWSTR::null(),
                WS_CHILD
                    | WS_VISIBLE
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                        LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS,
                    ),
                0,
                0,
                600,
                400,
                Some(parent),
                None,
                Some(hinst),
                None,
            )
            .expect("lv")
        };
        unsafe {
            let ex = windows::Win32::UI::Controls::LVS_EX_FULLROWSELECT;
            SendMessageW(
                lv,
                windows::Win32::UI::Controls::LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(ex as usize)),
                Some(LPARAM(ex as isize)),
            );
            for (idx, (title, cx)) in [("Name\0", 220i32), ("Date modified\0", 180i32)]
                .into_iter()
                .enumerate()
            {
                let mut col_t: Vec<u16> = title.encode_utf16().collect();
                let col = windows::Win32::UI::Controls::LVCOLUMNW {
                    mask: windows::Win32::UI::Controls::LVCF_FMT
                        | windows::Win32::UI::Controls::LVCF_WIDTH
                        | windows::Win32::UI::Controls::LVCF_TEXT
                        | windows::Win32::UI::Controls::LVCF_SUBITEM,
                    fmt: windows::Win32::UI::Controls::LVCFMT_LEFT,
                    cx,
                    pszText: PWSTR(col_t.as_mut_ptr()),
                    iSubItem: idx as i32,
                    ..Default::default()
                };
                SendMessageW(
                    lv,
                    windows::Win32::UI::Controls::LVM_INSERTCOLUMNW,
                    Some(WPARAM(idx)),
                    Some(LPARAM(&col as *const _ as isize)),
                );
            }
            let _ = MoveWindow(lv, 0, 0, 600, 400, false);
            SendMessageW(lv, LVM_SETITEMCOUNT, Some(WPARAM(2)), Some(LPARAM(0)));
        }

        let mut arena = Vec::new();
        let mut entries = Vec::new();
        for name in ["B550", "Telegram Desktop"] {
            let u16s: Vec<u16> = name.encode_utf16().collect();
            let off = arena.len() as u32;
            arena.extend_from_slice(&u16s);
            entries.push(EntryRecord {
                name_offset: off,
                name_len: u16s.len() as u16,
                ext_offset: 0,
                attrs: FILE_ATTR_DIRECTORY,
                reparse_tag: 0,
                size: 0,
                modified_ft: 0,
            });
        }
        let mut snap = DirSnapshot::new(Arc::new(WidePath::from_str_lossless(r"I:\Downloads")));
        snap.append_batch(
            &RawBatch {
                name_arena: arena,
                entries,
                created_ft: Vec::new(),
                accessed_ft: Vec::new(),
                recycle_meta: None,
            },
            crate::model::entry::StorageLimits::default(),
        )
        .unwrap();
        let k0 = snap.entry_key(0);
        let k1 = snap.entry_key(1);
        let mut selected = HashSet::new();
        selected.insert(k0.clone());
        let mut view = CommittedView {
            location: Location::FsPath(WidePath::from_str_lossless(r"I:\Downloads")),
            snapshot: Arc::new(snap),
            ordered_indices: vec![0, 1],
            base_sorted: None,
            stats: Default::default(),
            sort: SortSpec {
                column: SortColumn::Name,
                direction: SortDirection::Ascending,
            },
            filter_text: String::new(),
            show_hidden: false,
            selected_keys: selected,
            focused_key: Some(k0.clone()),
            top_anchor_key: None,
            keep_focused_visible: true,
            is_streaming: false,
            is_dirty: false,
        };

        // Initially select row 0 ("B550")
        let plan0 = build_selection_only_plan(&view);
        crate::ui::listview::apply_selection_sync_plan(lv, &plan0);

        // Hit-test row 1 ("Telegram Desktop") across subitem/whitespace x=320
        let mut rc1 = RECT::default();
        unsafe {
            SendMessageW(
                lv,
                LVM_GETITEMRECT,
                Some(WPARAM(1)),
                Some(LPARAM(&mut rc1 as *mut _ as isize)),
            );
        }
        let mut ht = LVHITTESTINFO {
            pt: POINT {
                x: 320,
                y: (rc1.top + rc1.bottom) / 2,
            },
            ..Default::default()
        };
        let hit = unsafe {
            SendMessageW(
                lv,
                LVM_SUBITEMHITTEST,
                None,
                Some(LPARAM(&mut ht as *mut _ as isize)),
            )
            .0
        };
        assert_eq!(hit, 1);

        // Sync selection exclusively to hit row 1
        let ei = view.entry_index_at_row(hit as usize).unwrap();
        let hit_key = view.snapshot.entry_key(ei);
        view.selected_keys.clear();
        view.selected_keys.insert(hit_key.clone());
        view.focused_key = Some(hit_key.clone());
        let plan1 = build_selection_only_plan(&view);
        crate::ui::listview::apply_selection_sync_plan(lv, &plan1);

        let _ = LVIF_STATE;
        let st0 = unsafe {
            SendMessageW(
                lv,
                LVM_GETITEMSTATE,
                Some(WPARAM(0)),
                Some(LPARAM((LVIS_SELECTED.0 | LVIS_FOCUSED.0) as isize)),
            )
            .0 as u32
        };
        let st1 = unsafe {
            SendMessageW(
                lv,
                LVM_GETITEMSTATE,
                Some(WPARAM(1)),
                Some(LPARAM((LVIS_SELECTED.0 | LVIS_FOCUSED.0) as isize)),
            )
            .0 as u32
        };
        assert_eq!(st0, 0, "old selection B550 must be cleared");
        assert_eq!(
            st1 & (LVIS_SELECTED.0 | LVIS_FOCUSED.0),
            LVIS_SELECTED.0 | LVIS_FOCUSED.0,
            "right-clicked Telegram Desktop must be selected and focused"
        );
        assert_eq!(view.selected_keys.len(), 1);
        assert!(view.selected_keys.contains(&k1));
        assert!(!view.selected_keys.contains(&k0));

        unsafe {
            let _ = DestroyWindow(parent);
        }
    }

    #[test]
    fn operation_summary_omits_zeros_groups_folder_and_avoids_orphan_bullets() {
        let res = crate::shell::ops_sta::WriteResult {
            operation_id: 42,
            verb: WriteVerb::PermanentDelete,
            outcomes: vec![
                crate::shell::ops_sta::ItemOutcome {
                    source: r"C:\Users\CDAND\Pictures\Screenshots\april.carter.official_2025.jpg"
                        .to_string(),
                    destination: None,
                    status: ItemStatus::Skipped,
                },
                crate::shell::ops_sta::ItemOutcome {
                    source: r"C:\Users\CDAND\Pictures\Screenshots\artistic_diffusion_2024.jpg"
                        .to_string(),
                    destination: None,
                    status: ItemStatus::Cancelled,
                },
                crate::shell::ops_sta::ItemOutcome {
                    source: r"C:\Users\CDAND\Pictures\Screenshots\another_cancelled.jpg"
                        .to_string(),
                    destination: None,
                    status: ItemStatus::Cancelled,
                },
            ],
            aborted: true,
            affected_locations: Vec::new(),
            error_message: Some("Operation cancelled.".to_string()),
            completed_pairs: Vec::new(),
            archive_password_needed: None,
            recycle_vetoed: Vec::new(),
            merged_into_existing: false,
            child_problems: Default::default(),
            identities: Vec::new(),
            refusal: None,
        };

        let (title, heading, body, details, icon, copy_text) = format_operation_summary(&res);
        assert_eq!(title, "Delete Summary");
        assert_eq!(heading, "Delete cancelled");
        assert_eq!(icon, MessageIcon::Warning);
        assert!(body.contains("1 skipped"));
        assert!(body.contains("2 cancelled"));
        assert!(!body.contains("Completed:"));
        assert!(!body.contains("Failed:"));
        assert!(!body.contains("Unknown:"));
        assert!(!body.contains("Operation cancelled."));
        assert!(body.contains(r"Folder: C:\Users\CDAND\Pictures\Screenshots"));

        let det = details.expect("expected affected item details");
        assert!(!det.contains("•\n"));
        assert!(det.contains("april.carter.official_2025.jpg — Skipped"));
        assert!(det.contains("artistic_diffusion_2024.jpg — Cancelled"));

        let copy = copy_text.expect("expected copy text");
        assert!(copy.contains(
            r"C:\Users\CDAND\Pictures\Screenshots\april.carter.official_2025.jpg — Skipped"
        ));
    }

    #[test]
    fn operation_summary_lists_problems_inside_folders() {
        let mut child_problems = crate::shell::ops_sta::ChildProblems::default();
        let child = WidePath::from_os_str(r"C:\A\dir\sub\bad.txt".as_ref());
        child_problems.add(&child, ItemStatus::Failed(32), None);
        let res = crate::shell::ops_sta::WriteResult {
            operation_id: 1,
            verb: WriteVerb::Copy,
            outcomes: vec![crate::shell::ops_sta::ItemOutcome {
                source: r"C:\A\dir".to_string(),
                destination: None,
                status: ItemStatus::Failed(32),
            }],
            aborted: false,
            affected_locations: Vec::new(),
            error_message: None,
            completed_pairs: Vec::new(),
            archive_password_needed: None,
            recycle_vetoed: Vec::new(),
            merged_into_existing: false,
            child_problems,
            identities: Vec::new(),
            refusal: None,
        };
        let (_, _, _, details, _, copy_text) = format_operation_summary(&res);
        for text in [details.unwrap(), copy_text.unwrap()] {
            assert!(text.contains("Inside folders: 1 failed"), "{text}");
            assert!(
                text.contains(r"C:\A\dir\sub\bad.txt — Failed (error 32)"),
                "{text}"
            );
        }
    }

    #[test]
    fn drag_tab_hover_transition_starts_keeps_and_cancels_correctly() {
        // Inactive tab starts countdown
        assert_eq!(
            resolve_drag_tab_hover_transition(None, Some((1, 200)), 0),
            DragTabHoverAction::Start(200)
        );
        // Repeating DragOver inside the same inactive tab does not reset countdown
        assert_eq!(
            resolve_drag_tab_hover_transition(Some(200), Some((1, 200)), 0),
            DragTabHoverAction::Keep
        );
        // Moving to a different inactive tab restarts countdown for that tab
        assert_eq!(
            resolve_drag_tab_hover_transition(Some(200), Some((2, 300)), 0),
            DragTabHoverAction::Start(300)
        );
        // Moving onto active tab cancels pending countdown
        assert_eq!(
            resolve_drag_tab_hover_transition(Some(200), Some((0, 100)), 0),
            DragTabHoverAction::Cancel
        );
        // Leaving tabs / DragLeave cancels pending countdown, or keeps idle when none
        assert_eq!(
            resolve_drag_tab_hover_transition(Some(200), None, 0),
            DragTabHoverAction::Cancel
        );
        assert_eq!(
            resolve_drag_tab_hover_transition(None, None, 0),
            DragTabHoverAction::Keep
        );
    }

    #[test]
    fn recycle_veto_question_defaults_to_no_and_lists_items() {
        let veto = RecycleVetoPrompt {
            body: "body".to_string(),
            details: Some("a\nb".to_string()),
            identities: Vec::new(),
        };
        let mut opts = build_delete_confirm_options("Confirm Permanent Delete", &veto.body);
        apply_recycle_veto(&mut opts, &veto);
        assert_eq!(opts.default_button, MessageResult::No);
        assert_eq!(opts.details, Some("a\nb"));
    }

    #[test]
    fn approved_permanent_delete_is_not_reported_as_failed() {
        let mut res = crate::shell::ops_sta::WriteResult {
            operation_id: 1,
            verb: WriteVerb::Recycle,
            outcomes: vec![crate::shell::ops_sta::ItemOutcome {
                source: r"C:\A\big.iso".to_string(),
                destination: None,
                status: ItemStatus::Unknown,
            }],
            aborted: false,
            affected_locations: Vec::new(),
            error_message: None,
            completed_pairs: Vec::new(),
            archive_password_needed: None,
            recycle_vetoed: Vec::new(),
            merged_into_existing: false,
            child_problems: Default::default(),
            identities: Vec::new(),
            refusal: None,
        };
        let (_, heading, body, details, icon, _) = format_operation_summary(&res);
        assert_eq!(heading, "Deleted without a Recycle Bin copy");
        assert_eq!(icon, MessageIcon::Warning);
        assert!(body.contains("1 not in the Recycle Bin"));
        assert!(details.unwrap().ends_with("Not in the Recycle Bin"));

        // With an error the same status means the item was never processed.
        res.error_message = Some("Item not found".to_string());
        assert_eq!(format_operation_summary(&res).1, "Delete failed");
    }

    #[test]
    fn delete_confirm_options_default_to_yes() {
        let opts = build_delete_confirm_options(
            "Confirm Permanent Delete",
            "Permanently delete 2 selected items?",
        );
        assert_eq!(opts.title, "Confirm Permanent Delete");
        assert_eq!(opts.body, "Permanently delete 2 selected items?");
        assert_eq!(opts.icon, MessageIcon::Warning);
        assert_eq!(opts.buttons, MessageButtons::YesNo);
        assert_eq!(opts.default_button, MessageResult::Yes);
        assert!(opts.heading.is_none());
        assert!(opts.details.is_none());
        assert!(opts.copy_text.is_none());
    }

    #[test]
    fn focus_restore_resolution_remembers_child_and_falls_back_to_active_list() {
        let hwnd_main = HWND(100 as *mut _);
        let hwnd_list = HWND(200 as *mut _);
        let hwnd_tree = HWND(300 as *mut _);
        let hwnd_hidden = HWND(400 as *mut _);
        let hwnd_other = HWND(500 as *mut _);

        assert_eq!(
            should_remember_focused_child(HWND::default(), hwnd_main, false),
            None
        );
        assert_eq!(
            should_remember_focused_child(hwnd_main, hwnd_main, false),
            None
        );
        assert_eq!(
            should_remember_focused_child(hwnd_other, hwnd_main, false),
            None
        );
        assert_eq!(
            should_remember_focused_child(hwnd_tree, hwnd_main, true),
            Some(hwnd_tree)
        );

        let restorable = |h: HWND| h == hwnd_list || h == hwnd_tree;
        assert_eq!(
            resolve_restore_focus_target(
                Some(hwnd_tree),
                Some(0),
                hwnd_main,
                hwnd_list,
                restorable
            ),
            hwnd_main
        );
        assert_eq!(
            resolve_restore_focus_target(Some(hwnd_tree), None, hwnd_main, hwnd_list, restorable),
            hwnd_tree
        );
        assert_eq!(
            resolve_restore_focus_target(None, None, hwnd_main, hwnd_list, restorable),
            hwnd_list
        );
        assert_eq!(
            resolve_restore_focus_target(Some(hwnd_main), None, hwnd_main, hwnd_list, restorable),
            hwnd_list
        );
        assert_eq!(
            resolve_restore_focus_target(Some(hwnd_hidden), None, hwnd_main, hwnd_list, restorable),
            hwnd_list
        );
    }

    #[test]
    fn focus_restore_win32_predicate_skips_hidden_child_and_falls_back_to_visible_list() {
        use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SW_SHOWNOACTIVATE, ShowWindow, WS_CHILD, WS_POPUP,
            WS_VISIBLE,
        };

        let hinst: HINSTANCE =
            unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
        let cls: Vec<u16> = "STATIC\0".encode_utf16().collect();
        let parent = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(cls.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                -2000,
                -2000,
                200,
                200,
                None,
                None,
                Some(hinst),
                None,
            )
            .expect("parent")
        };
        let child_visible = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(cls.as_ptr()),
                PCWSTR::null(),
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                50,
                50,
                Some(parent),
                None,
                Some(hinst),
                None,
            )
            .expect("child_visible")
        };
        let child_saved = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(cls.as_ptr()),
                PCWSTR::null(),
                WS_CHILD | WS_VISIBLE,
                60,
                0,
                50,
                50,
                Some(parent),
                None,
                Some(hinst),
                None,
            )
            .expect("child_saved")
        };
        let child_hidden = unsafe {
            CreateWindowExW(
                Default::default(),
                PCWSTR(cls.as_ptr()),
                PCWSTR::null(),
                WS_CHILD,
                120,
                0,
                50,
                50,
                Some(parent),
                None,
                Some(hinst),
                None,
            )
            .expect("child_hidden")
        };

        // Note: IsWindowVisible requires parent to be visible too.
        unsafe {
            let _ = ShowWindow(parent, SW_SHOWNOACTIVATE);
        }

        let pred = |h: HWND| is_restorable_child_hwnd(parent, h);
        assert!(pred(child_visible));
        assert!(pred(child_saved));
        assert!(!pred(child_hidden));

        assert_eq!(
            resolve_restore_focus_target(Some(child_saved), None, parent, child_visible, pred),
            child_saved
        );
        assert_eq!(
            resolve_restore_focus_target(Some(child_hidden), None, parent, child_visible, pred),
            child_visible
        );

        unsafe {
            let _ = EnableWindow(child_saved, false);
        }
        assert!(!pred(child_saved));
        assert_eq!(
            resolve_restore_focus_target(Some(child_saved), None, parent, child_visible, pred),
            child_visible
        );

        unsafe {
            let _ = DestroyWindow(parent);
        }
    }

    #[test]
    fn permanent_delete_key_handles_shift_and_numpad_del_under_numlock() {
        let make_lp = |scan: u8, extended: bool| {
            LPARAM(((scan as isize) << 16) | if extended { 1 << 24 } else { 0 })
        };

        let dedicated_del = make_lp(0x53, true);
        assert!(!is_permanent_delete_key(
            VK_DELETE.0,
            dedicated_del,
            false,
            false
        ));
        assert!(!is_permanent_delete_key(
            VK_DELETE.0,
            dedicated_del,
            false,
            true
        ));
        assert!(is_permanent_delete_key(
            VK_DELETE.0,
            dedicated_del,
            true,
            false
        ));
        assert!(is_permanent_delete_key(
            VK_DELETE.0,
            dedicated_del,
            true,
            true
        ));

        let numpad_del = make_lp(0x53, false);
        assert!(!is_permanent_delete_key(
            VK_DELETE.0,
            numpad_del,
            false,
            false
        ));
        assert!(is_permanent_delete_key(
            VK_DELETE.0,
            numpad_del,
            true,
            false
        ));
        assert!(is_permanent_delete_key(VK_DELETE.0, numpad_del, true, true));
        // Windows sends a synthetic Shift-up before non-extended Numpad Del when NumLock is ON.
        assert!(is_permanent_delete_key(
            VK_DELETE.0,
            numpad_del,
            false,
            true
        ));

        assert!(!is_permanent_delete_key(
            VK_DELETE.0,
            LPARAM(0),
            false,
            true
        ));
        assert!(is_permanent_delete_key(VK_DELETE.0, LPARAM(0), true, true));
        assert!(!is_permanent_delete_key(
            VK_RETURN.0,
            numpad_del,
            true,
            true
        ));
    }

    #[test]
    fn empty_folder_paste_routes_only_on_empty_surface_outside_edit_controls() {
        assert!(should_route_empty_folder_paste(true, false, false, false));
        assert!(!should_route_empty_folder_paste(true, true, false, false));
        assert!(!should_route_empty_folder_paste(false, false, false, false));
        assert!(!should_route_empty_folder_paste(true, false, true, false));
        assert!(!should_route_empty_folder_paste(true, false, false, true));
    }

    #[test]
    fn bench_and_test_sessions_never_use_the_real_settings_file() {
        let normal = LaunchOptions {
            initial_location: None,
            select_entry: None,
            limits: StorageLimits::default(),
            fake_mode: None,
            bench_actions: Vec::new(),
            bench_exit_after_settled_ms: None,
            metrics: None,
            settings_override: None,
            theme_override: None,
            size_override: None,
            relaunch_tabs: RelaunchTabs::default(),
            shell_integrations: true,
        };
        assert!(!normal.is_bench_or_test_session());
        assert!(normal.may_use_settings_file());

        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "lc-session-settings-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir(&dir).unwrap();
        let metrics = Arc::new(MetricsSink::open(dir.join("m.jsonl"), 0).unwrap());

        let mut sessions: Vec<(&str, LaunchOptions)> = Vec::new();
        let mut add = |name, change: &dyn Fn(&mut LaunchOptions)| {
            let mut opts = normal.clone();
            change(&mut opts);
            sessions.push((name, opts));
        };
        add("bench action", &|o| o.bench_actions.push("quit".into()));
        add("bench exit", &|o| o.bench_exit_after_settled_ms = Some(0));
        add("metrics", &|o| o.metrics = Some(Arc::clone(&metrics)));
        add("fake dir", &|o| o.fake_mode = FakeMode::parse("slow:1"));
        add("theme", &|o| o.theme_override = Some(ThemeKind::Dark));
        add("size", &|o| o.size_override = Some((800, 600)));
        add("entry cap", &|o| o.limits.max_entries = 1);
        add("memory cap", &|o| o.limits.max_bytes = 1);

        for (name, mut opts) in sessions {
            assert!(opts.is_bench_or_test_session(), "{name}");
            assert!(!opts.may_use_settings_file(), "{name}");
            let (_, path, notice) = opts.load_session_settings();
            assert_eq!((path, notice), (None, None), "{name}");

            let given = dir.join("settings.json");
            opts.settings_override = Some(given.clone());
            let (_, path, _) = opts.load_session_settings();
            assert_eq!(path, Some(given), "{name}");
        }
        drop(metrics);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_op_history_enforces_entry_detail_and_reveal_bounds() {
        let mut hist = RecentOpHistory::default();
        let big_detail = "é".repeat(MAX_RECENT_OP_DETAIL_CHARS + 500);
        let many_keys: Vec<EntryKey> = (0..(MAX_RECENT_OP_REVEAL_KEYS + 30))
            .map(|i| EntryKey::from_slice(&format!("f{i}.txt").encode_utf16().collect::<Vec<_>>()))
            .collect();

        for i in 0..(MAX_RECENT_OP_HISTORY + 5) {
            hist.push(
                format!("Op {i}"),
                big_detail.clone(),
                Some((WidePath::from_str_lossless(r"C:\Dest"), many_keys.clone())),
                i % 2 == 0,
            );
        }

        assert_eq!(hist.entries().len(), MAX_RECENT_OP_HISTORY);
        let newest = hist.get(0).unwrap();
        assert_eq!(newest.summary, format!("Op {}", MAX_RECENT_OP_HISTORY + 4));
        assert!(newest.detail.ends_with('…'));
        assert_eq!(
            newest.detail.chars().count(),
            MAX_RECENT_OP_DETAIL_CHARS + 1
        );
        assert_eq!(
            newest.reveal_target.as_ref().unwrap().1.len(),
            MAX_RECENT_OP_REVEAL_KEYS
        );

        hist.clear();
        assert!(hist.entries().is_empty());
    }
}
