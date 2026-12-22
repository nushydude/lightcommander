# LightCommander v1 Architecture

## Threading & Execution Model

LightCommander separates the Win32 UI thread from all filesystem, projection, icon, monitoring, and COM write operations:

| Thread / Pool | Purpose | Lifetime & Ordering |
|---|---|---|
| **UI Thread (STA)** (`src/main.rs`, `src/ui/window.rs`) | `OleInitialize`, main `HWND`, chrome custom paint, virtual `SysListView32`, `ThisPcView` (`src/ui/this_pc_view.rs`), `SysTreeView32`, modal dialogs via `DeferredUiAction` | Always responsive (`WM_NULL` p95 `<= 50 ms`). Never performs blocking disk or COM calls while holding `RefCell` borrows. |
| **Local Reader** (`src/jobs/mod.rs`) | 1 worker for fixed-drive folders and This PC (`FindFirstFileExW` / `FindNextFileW`); newest request first, one queued read per tab | Fast local loads (`S` / `L`) never queue behind network paths, archives or the Recycle Bin. |
| **Virtual Reader** (`src/jobs/mod.rs`) | 2-worker bounded queue for the Recycle Bin and archives on fixed drives | Slow local views delay neither folder loads nor network reads. The member index of the last ZIP, TAR or TAR.GZ read is kept (up to 16 MB, checked against the file's identity, size and times), so opening another folder in it does not read the archive again. |
| **Remote / Slow Reader** (`src/jobs/mod.rs`) | 2-worker bounded queue (`BlockingQueue`, cap 16) for UNC/non-fixed/fake slow paths, including archives stored there | `lc-read-abort` calls `CancelSynchronousIo` for cancelled reads, so a hung share gives its worker back and never blocks local tabs. |
| **Projection Worker** (`src/jobs/mod.rs`) | Single-slot sort & filter (`src/model/sort.rs`, `src/model/filter.rs`) | Runs full sort/projection off UI thread when no base sort cache exists. |
| **Icon / Type Worker** (`src/jobs/mod.rs`) | Background `SHGetFileInfoW` resolution keyed by normalized `(extension/DIR, dpi)` | Results cached once per type/DPI in `IconCache` + `HIMAGELIST`. |
| **Drive catalog** (`lc-drives`, `src/fs/drives.rs`) | Fast logical-drive pass, then one capacity/USB probe per fixed or removable letter C–Z | Network, optical, and floppy letters stay on the fast pass. Results merge into the UI catalog so a later fast rescan keeps space that was already measured. Local Reader This PC enumeration also uses the fast pass. |
| **Thumbnail worker** (`lc-thumb`, `src/fs/thumbs.rs`) | Latest-slot WIC and `IShellItemImageFactory` decode, 128 px edge, up to 256 cached slots | Raster images (JPEG, PNG, GIF, BMP, TIFF, WebP, HEIC, HEIF, AVIF) decode via WIC up to 32 MiB; video, PDF, SVG, ICO, and fallbacks use shell thumbnails up to 4 GiB (`SIIGBF_INCACHEONLY` for cloud/offline placeholders). Failures are remembered until the next navigation. |
| **Eject worker** (`lc-eject`, `src/fs/eject.rs`) | `CM_Request_Device_EjectW` for removable media and USB fixed disks. Lock/dismount/eject is only a fallback for removable media after a non-veto PnP failure. Fixed disks that are not USB are refused before any device call | One eject at a time. The system drive returns before any device call. The UI confirms first, with No as the default button, and checks the drive again when the user answers |
| **Jump list** (`src/shell/jumplist.rs`) | `ICustomDestinationList` commit, and the settings merge that records an unpin, both run after the `RefCell` is released | Categories stay separate and inside the shell slot budget. Test, benchmark, and metrics sessions do not write the user's jump list. A settings file over 256 KiB is left unchanged |
| **Settings saver** (`lc-settings`, `src/settings.rs`) | Debounced save (300 ms, at most 2 s) that merges this window's changes into the file | Keeps unsaved fields until they are on disk and repeats failed saves every 2 s. Closing and the update relaunch wait at most 3 s. A damaged file is never replaced before its backup exists; an unreadable file is left alone. |
| **Directory Watcher** (`src/fs/watcher.rs`) | Overlapped `ReadDirectoryChangesW` with `CancelIoEx` + `GetOverlappedResult` drain | Coalesces bursts over 150 ms windows; exits cleanly on tab switch/close. |
| **Shell Ops STA (`OpsStaHost`)** (`src/shell/ops_sta.rs`) | Dedicated lazy message-pumping COM STA (`COINIT_APARTMENTTHREADED`) for `IFileOperation` | Spawned on demand on first Copy/Move/Recycle; single active write batch enforced. |

## Core Data & Memory Design

- **Compact Snapshot (`src/model/entry.rs`)**:
  - Each `EntryRecord` is 32 bytes (`#[repr(C)]`, compile-time asserted), paired with one contiguous UTF-16 `name_arena` (`Vec<u16>`). This PC keeps the drive root (`C:\`) in that arena; volume labels and free space are display text only.
  - Enforces default caps (`DEFAULT_MAX_ENTRIES = 1,000,000`, `DEFAULT_MAX_STORAGE_BYTES = 96 MiB`).
- **Inactive Tab Cache (`src/model/tab.rs`)**:
  - `InactiveCache` retains up to `16 MiB` of recently used inactive tab `Arc<DirSnapshot>`s via LRU eviction, keeping 10 open S tabs settled around ~4 MiB Private Working Set.
- **Cached Base Sort & Fast Filtering (`src/model/filter.rs`, `src/model/tab.rs`, `src/ui/window.rs`)**:
  - When an unfiltered listing finishes sorting, `CommittedView::base_sorted` caches `(SortSpec, show_hidden, ordered_indices)`.
  - Subsequent filter typing or clearing filters via `filter_sorted_indices` directly over `base_sorted` without re-sorting, eliminating sort spikes on 100k-entry folders.
- **Name ordering (`src/model/sort.rs`)**: Uses precomputed `LCMapStringEx` sort keys that match `StrCmpLogicalW`. Names outside the verified character ranges, and groups under 32, are compared directly. Projection sorts check their cancel flag throughout.
- **Generation Gating & Streaming (`src/fs/enum_dir.rs`, `src/ui/window.rs`)**:
  - Every `TabState` increments `(tab_id, nav_gen, view_rev)` monotonically. Worker batches carrying stale generations are discarded and counted in `MetricsSink`.
  - First batch flushes at 64 entries or `20 ms` (`FIRST_BATCH_US`), painting the initial viewport before remaining entries stream in 4,096-entry batches.
- **Deferred UI & Safe ComCtl Usage (`src/ui/window.rs`)**:
  - Context menus, `MessageBoxW` prompts, `IFileOpenDialog`, `DoDragDrop`, and `ShellExecuteExW` (`OpenFileViaShell`) are queued into `WindowInner::deferred_ui` and executed in `drain_deferred_ui` after dropping `RefCell<WindowInner>` borrows, preventing Win32 re-entrant borrow panics and blank-row paint glitches.
  - `sync_tooltips` tracks `tooltip_count` so `TTM_ADDTOOLW` is called once per toolbar slot and updated via `TTM_NEWTOOLRECTW`/`TTM_UPDATETIPTEXTW` (preventing Win32 tooltip heap growth under heavy churn).
  - `AddClipboardFormatListener`, `RegisterDragDrop`, and drive/known-folder discovery are deferred past `first_page_painted` via `WM_APP_DEFER_INIT`.
- **Crash log (`src/crash.rs`)**: A panic hook appends every panic, also those caught later, to `%LocalAppData%\LightCommander\crash.log` (256 KB, one older file kept). It is local only and may contain file names. Stack entries are offsets into the exe, to be looked up in the PDB of the same release. Test and benchmark sessions log beside the `--test-settings` file or not at all. Long-lived workers run each task in `crash::catch` and must answer the request when it returns `None`.
- **Safe File Mutations (`src/shell/{file_ops,transfer,clipboard,dnd,ops_sta}.rs`)**:
  - **Native High-Speed Copy & Move (`src/shell/transfer.rs`, `src/ui/transfer_dialog.rs`)**: `WriteVerb::Copy` and `WriteVerb::Move` execute natively via O(1) same-volume `MoveFileExW` and files staged with `CopyFile2` and renamed into place (a `4 MiB` `ReadFile`/`WriteFile` copy is the fallback). The copy callback checks that the file being read is the one that was verified, and its length at the end. A move keeps its source when named streams did not arrive. Merging folders on one volume renames whatever does not exist there yet. Transfers have timestamp preservation, **Pause/Resume** (`Condvar`), **Cancel** (atomic partial-file cleanup), and interactive conflict resolution (`Replace`, `Keep both`, `Skip`, `Cancel`) in a themed Win32 progress window without Windows Explorer copy dialogs.
  - `New folder` (`CreateDirectoryW`) and inline `Rename` (`MoveFileExW` with `FileIdentity` handle verification, extension-change confirmation, reserved name validation, and collision rejection).
  - Clipboard `CF_HDROP` + `CFSTR_PREFERREDDROPEFFECT` with listener-contention retry (`open_clipboard_retry`), target loop prevention (`validate_transfer_targets`), and OLE `CFSTR_PERFORMEDDROPEFFECT` / `CFSTR_PASTESUCCEEDED` handoff.
  - `IFileOperation` Recycle Bin (`FOFX_RECYCLEONDELETE`) validates non-null `PostDeleteItem` shell items so permanent-delete policy fallbacks cannot happen silently. Explicit `Shift+Delete` or user-confirmed policy fallback runs `delete_paths_permanently_no_follow` using Win32 APIs without recursing into junctions/symlinks.
  - Before recycling, the ops worker compares each item's size with the Recycle Bin capacity of its volume, and the progress sink stops any delete the shell would make permanent. A delete the user confirms afterwards checks that each item is still the one they were asked about.
  - Copy, move and replace compare real file identity, not path text, so a junction, `subst` drive or share name cannot make an item replace itself or go into its own subfolder. A move flushes each copy to another volume, then opens the source without sharing writes, checks its identity, size and modification time, and deletes it through that same handle.

## Self-Contained Integrations & Native Updater

- **Companion App Launcher (`src/shell/companions.rs`)**: Lazily resolves `LightPad` and `LightFrame` installations (sibling folders, `%LocalAppData%`, `%ProgramFiles%`, or HKCU/HKLM registry metadata) with zero startup overhead. Smart `OpenFocused` routes images directly to LightFrame and text/code files to LightPad without delegating folder browsing or property sheets to Windows Explorer.
- **Native Themed Modal Dialogs (`src/ui/update_dialog.rs`, `src/ui/properties_dialog.rs`)**: Self-contained Win32 dialogs styled with DWM dark title bars and LightCommander's palette. The Properties dialog calculates directory sizes on a cancellable background worker without following reparse points.
- **Auto-Updater (`src/update.rs`)**: Deferred by `8 s` past launch (skipped in benchmark/test sessions) so startup latency is unaffected. Fetches `latest.json` over HTTPS via WinHTTP (`WinHttp`), enriches combined release notes via GitHub Releases/Compare APIs, verifies SHA-256 digests with Windows CNG (`BCrypt`), atomically swaps `LightCommander.exe` via `.tmp`/`.old`, and cleans up `.old` on `--relaunch`.
- **Test and benchmark sessions (`src/ui/window.rs`)**: Test, benchmark and metrics sessions use only the settings file given with `--test-settings`. Without one they run on defaults and neither read nor write the user's `settings.json`.
