# Project Backlog

Canonical, git-tracked backlog for deferred enhancements, performance work, bug fixes, tech debt, and cleanups. Record new backlog items here (or via `node scripts/backlog.js add`) instead of creating standalone backlog markdown files.

## Conventions

- **Priority:** `P0` (critical), `P1` (high), `P2` (medium), `P3` (low / structural)
- **Category:** `perf`, `ux`, `cleanup`, `bug`, `feature`, `arch`
- **Area:** matches `docs/agent-context.json` areas (`app`, `bench`, `docs`, `fs`, `model`, `quicklook`, `release`, `scripts`, `shell`, `ui`)
- **Effort:** `S` (< half day), `M` (1-2 days), `L` (multi-day; split before implementing)
- **Status:** `open`, `in-progress`, `blocked`, `done`, `wontfix`

```powershell
node scripts/backlog.js list --priority P1
node scripts/backlog.js add --title "..." --priority P2 --category perf --area ui --effort S --ref "src/ui/window.rs"
node scripts/backlog.js status BL-001 done --note "Shipped in commit ..."
node scripts/backlog.js check
```

## Agent Execution Contract

Follow this lifecycle whenever asked to work one or more `BL-###` items (from any coding agent):

1. **Select & scope:** Pick the requested `BL-###` ID (or the highest-priority `open` item via `node scripts/backlog.js list --priority P1`). Read the item's `Ref / Notes`, any linked docs, and the area's bounded context via `powershell -File scripts/agent-context.ps1 -Area <area>`.
2. **Claim before editing:** Mark the item in progress (`node scripts/backlog.js status BL-NNN in-progress`). Keep one item (or one tightly coupled small batch) per commit. Split `L`-effort items into smaller `S`/`M` items via `node scripts/backlog.js add` before coding.
3. **Hard guardrails:**
   - Work strictly in the primary checkout (`C:\Users\CDAND\Projects\lightcommander`); preserve unrelated working-tree changes and never run destructive git resets or broad deletes.
   - Keep the Win32 UI thread (STA) non-blocking (`WM_NULL` p95 `<= 50 ms`) and never perform blocking disk or COM calls while holding `RefCell` borrows; queue modals, menus, and shell launches via `DeferredUiAction`.
   - Preserve LightCommander's file safety invariants: no silent permanent delete, no recursive junction/symlink traversal, atomic staged replace, and `FileIdentity` verification before destructive or transfer dispatch.
   - Never mutate the user's real taskbar jump list, Default File Explorer registry keys, or `%LocalAppData%\LightCommander\settings.json` in tests.
   - Do not bump versions (`scripts/bump-version.mjs`), push to `origin`, or trigger releases unless explicitly asked.
4. **Implement & verify:** Add or update focused unit/regression tests alongside the change. Run the area's verification commands from `scripts/agent-context.ps1 -Area <area>`, and before committing Rust changes run `cargo fmt --all -- --check`, `cargo clippy --locked --workspace --all-targets -- -D warnings`, and `cargo test --locked --workspace -- --test-threads=1` (plus `node scripts/bump-version.mjs --check` if version or Cargo files changed).
5. **Close and commit:**
   - Mark the item closed in `BACKLOG.md` with `node scripts/backlog.js status BL-NNN done --note "<short outcome>"` (or `blocked --note "<reason>"` if blocked on user input).
   - Update `README.md` or `ARCHITECTURE.md` if user-facing behavior, shortcuts, menus, or modules changed.
   - Run `node scripts/backlog.js check`.
   - Stage only your changes and commit with a Conventional Commit message (`feat(scope): ...`, `fix(scope): ...`, `perf(scope): ...`, `refactor(scope): ...`, `chore(scope): ...`, `docs(scope): ...`) explaining **why** the change was made (referencing `(BL-NNN)`), since `scripts/generate-release-notes.mjs` builds release notes from commit subjects.
6. **Log discoveries:** Record any newly discovered out-of-scope bugs, cleanups, or follow-ups via `node scripts/backlog.js add ...` instead of expanding the current commit or creating standalone backlog docs.

## Active Backlog

| ID | Priority | Category | Area | Effort | Status | Title | Ref / Notes |
|---|---|---|---|---|---|---|---|
| BL-042 | P2 | perf | shell | M | open | Eliminate InFlightOpsSnapshot O(N*M) UI freeze, fix active/pending race, cache DnD same_volume, and fix O(N^2) transfer/recycle loops |  |
| BL-043 | P2 | perf | ui | M | open | Optimize ListView Select All, F2 inline rename allocations, and RefCell-safe ListView sync |  |
| BL-044 | P2 | perf | fs | M | open | Bound recursive search/folder-size memory with DFS, cap thumbnail pixel dimensions, and optimize Everything and archive clipboard extraction |  |
| BL-046 | P2 | perf | model | M | open | Add O(1) DirSnapshot key lookup and eliminate O(N)/O(K*N) UI-thread scans in chrome, commands, and window |  |
| BL-047 | P2 | perf | model | M | open | Precompute sort keys to eliminate O(N log N) heap allocations and tighten MultiMask/MultiRename/UNC-root gating |  |
| BL-048 | P3 | perf | app | S | open | Avoid startup sleep in cleanup_old_binary and harden long-path/bounded reads in undo, recycle_bin, and archive |  |

## Completed

| ID | Priority | Category | Area | Effort | Status | Title | Closed / Notes |
|---|---|---|---|---|---|---|---|
| BL-041 | P1 | bug | ui | S | done | Fix TreeView delete_children_of metadata leak, clipboard HGLOBAL leaks, shell context menu PIDL alignment, and update URL traversal | 2026-12-20: Removed TreeView subtree metadata before TVE_COLLAPSERESET, freed leaked clipboard HGLOBALs on error, paired PIDLs with WidePaths in open_shell_context_menu, fixed non-ASCII case-only rename and mounted-volume recycle safety, and blocked update URL path traversal. |
| BL-040 | P1 | bug | fs | M | done | Fix pending_icon_keys eviction deadlock, HICON leaks, per-tab LatestSlot drops, and watcher WAIT_FAILED spin | 2026-12-20: Cleared evicted keys from pending_icon_keys on BlockingQueue overflow, added Drop+take_hicon on IconTypeInfo to prevent HICON leaks, switched local/proj/search slots to per-tab coalescing BlockingQueue, cancelled thumb_cancel on shutdown, and handled WAIT_FAILED in watcher. |
| BL-045 | P1 | bug | model | S | done | Fix natural_cmp_u16 transitivity, GetMessageW loop, clamp_rect_to_monitor panic, CLI args, and WidePath/RecycleBin bugs | 2026-12-20: Fixed natural_cmp_u16 transitivity across ASCII punctuation/Unicode, GetMessageW error loop (.0 > 0), non-UTF-8 args_os(), clamp_rect_to_monitor small work area panic, WidePath <128 guard before u8 cast, and Recycle Bin entry_parent_dir. |
| BL-039 | P1 | bug | fs | S | done | Block NTFS junctions in archive compression and harden TAR/PAX parser and ZIP64 | 2026-12-20: Converted collect_compress_entries to iterative DFS skipping NTFS reparse points/junctions, enabled ZIP64 large_file for >=4 GiB entries, and hardened TAR/PAX parsing (bounds/UTF-8 boundary checks, PAX size= support, checked padding arithmetic). |
| BL-038 | P1 | bug | shell | S | done | Truncate staged copy to actual written bytes and tighten copy/delete symlink TOCTOU guards | 2026-12-20: Truncated pre-allocated staging files to cur_written when source shrinks during copy, opened source with FILE_FLAG_OPEN_REPARSE_POINT, re-verified directory attributes before recursive delete/recycle-empty descent, and recovered from poisoned TransferControl mutexes. |
| BL-011 | P3 | feature | ui | M | done | Explore a searchable command and shortcut reference | 2026-12-20: Added searchable in-memory Command & Shortcut Reference (Ctrl+Shift+P, F1, More -> Commands & shortcuts) reusing PickerDialogMode::CommandPalette to surface Quick Look, filters, selection, navigation, view, and file commands with live CommandEligibility and shortcuts. |
| BL-012 | P3 | feature | ui | M | done | Explore bounded session history for recent operation results | 2026-12-20: Added bounded in-memory-only RecentOpHistory (max 20 entries, max 64 reveal keys, max 2048-char detail) surfaced via More -> Recent operations submenu to reopen outcome details and reveal completed targets without persisting paths to settings.json. |
| BL-013 | P3 | ux | ui | S | done | Check keyboard and screen-reader access to custom controls | 2026-12-20: Improved custom control keyboard and screen-reader accessibility: This PC drive tiles now clamp narrow high-DPI layouts inside client width, render high-contrast focus rings, and sync accessible window text + NotifyWinEvent; chrome keyboard focus now skips disabled buttons, supports Space/Home/End, and notifies screen readers. |
| BL-014 | P3 | perf | fs | S | done | Measure peak memory before archive listing limits apply | 2026-12-20: Bounded intermediate HashMap and RawBatch allocations during archive directory listing against StorageLimits (entry count and byte budget) via enumerate_archive_dir_with_limits, verified with a 1,200-entry wide synthetic ZIP test. |
| BL-009 | P2 | perf | ui | S | done | Profile expensive cached filters before changing scheduling | 2026-12-20: Added should_filter_cached_inline thresholds to keep fast simple filters synchronous while offloading expensive regex/large-folder/large-selection cached filters to the cancellable latest-slot projection worker via Arc<Vec<u32>> without re-sorting, plus O(1) unfiltered selection pruning. |
| BL-036 | P2 | feature | ui | M | done | Support drag-and-drop reordering and folder pinning in the sidebar Pinned section | 2026-12-20: Implemented sidebar pin TVN_BEGINDRAGW reorder with TVM_SETINSERTMARK and Escape/right-click cancel, TreeDropTarget pin-slot vs row-body drop handling with zero-I/O DragOver and folder-only Drop validation, and unit tests. |
| BL-006 | P2 | perf | ui | M | done | Move slow breadcrumb and folder recovery probes off the UI thread | 2026-12-20: Made DirWatcher Drop retire asynchronously without stalling the UI thread, offloaded folder-unavailable ancestor recovery probes and cancellable breadcrumb sibling enumeration (up to 200 siblings + Open folder to view all), and added regression tests. |
| BL-005 | P2 | bug | fs | L | done | Keep archive Copy, Open and Quick Look distinct through password retries | 2026-12-20: Offloaded archive Copy, Open, and Quick Look extraction off the UI thread with ArchiveTempIntent preserved through password retries, retained full multi-selection on Copy, and isolated clipboard/same-stem temp files. |
| BL-017 | P2 | feature | quicklook | L | done | Bring Spacebar Quick Look Markdown rendering up to LightPad quality | 2026-12-20: Upgraded Quick Look Markdown renderer to structured block/inline RTF parsing with soft-wrapped paragraphs, nested lists, task boxes, strikethrough, aligned bordered RTF tables, shaded code/blockquotes, width-aware rules, and clean link labels without appended URLs. |
| BL-025 | P3 | bug | quicklook | S | done | Distinguish preview bitmap zoom from original image size | 2026-12-20: Retained original image dimensions and shell-thumbnail flag in PreviewContent::Image and updated Z zoom footer to distinguish Preview 1:1 and Thumbnail pixels from true 1:1; added tests. |
| BL-010 | P2 | perf | quicklook | M | done | Bound Quick Look work and guard publication of the latest preview | 2026-12-20: Replaced per-step Quick Look thread spawning with a single persistent latest-slot QuickLookWorker and generation-guarded publish_latest_payload for ordinary and PDF previews; added rapid-stepping and late-result tests. |
| BL-007 | P2 | perf | model | M | done | Budget both base and result views in inactive recursive searches | 2026-12-20: Budgeted both committed and saved_base_view in InactiveViewCache (16 MiB cap), parked inactive completed searches, restored/reloaded evicted base views cleanly, and added unit tests. |
| BL-015 | P3 | cleanup | docs | S | done | Align thumbnail documentation with current cache behavior | 2026-12-20: Updated README.md and ARCHITECTURE.md to match src/fs/thumbs.rs (128 px edge, 256 slot cap, 32 MiB WIC raster limit, and IShellItemImageFactory shell thumbnails up to 4 GiB with cache-only for cloud/offline). |
| BL-008 | P2 | ux | ui | M | done | Keep the active tab visible when the strip overflows | 2026-12-20: Included inter-tab gaps in ChromeLayout tab width math and shifted the visible tab window to keep the active tab visible on overflow; added 540px/1080px 96 DPI tests. |
| BL-022 | P2 | bug | quicklook | M | done | Preserve significant whitespace and mixed content in XML previews | 2026-12-20: Preserved inline mixed content, xml:space=preserve whitespace, and inline CDATA in XML previews while keeping block indentation for element-only XML. |
| BL-021 | P2 | bug | quicklook | M | done | Keep HTML table cells, numbered lists and image descriptions readable | 2026-12-20: Added visible cell separators and header bolding for HTML tables, ordered/nested list numbering for ol/ul/li, and [Image: alt] descriptions for img elements. |
| BL-020 | P2 | bug | quicklook | M | done | Preserve JSON member order, duplicate keys and numeric literals in rendered previews | 2026-12-20: Replaced serde_json::Value re-serialization with a single-pass source-token JSON/JSONC pretty-printer preserving member order, duplicate keys, exact numeric literals, comments, and truncated input. |
| BL-024 | P2 | bug | quicklook | M | done | Composite transparent images against the Quick Look background | 2026-12-20: Composite premultiplied PBGRA image previews over Quick Look palette.page background before bitmap creation so transparent PNG/ICO render without black fill or dark fringes in fit and zoom modes. |
| BL-023 | P2 | bug | quicklook | M | done | Avoid corrupt characters and misleading encoding labels in text previews | 2026-12-20: Trim only incomplete trailing UTF-8 bytes or UTF-16 high surrogates at 256 KiB cap, fall back to Windows-1252 with explicit (assumed) label for non-UTF-8 bytes, and add regression tests. |
| BL-019 | P2 | bug | quicklook | S | done | Route supported document extensions to their Quick Look renderers | 2026-12-20: Routed all classify_text_format extensions (xhtml, xaml, csproj, vcxproj, plist, rss, atom, config, manifest, resx, mdown, mkd, svg) to QuickLookKind::Text and rejected binary plists (bplist00) safely. |
| BL-035 | P2 | bug | ui | S | done | Allow Ctrl+V in newly opened empty folders | 2026-12-20: Routed Ctrl+V on hidden-list empty folder surface to Command::Paste outside edit controls and restored ListView focus when the first item appears; added unit test. |
| BL-026 | P1 | bug | shell | M | done | Make Win+E open LightCommander when Windows ignores the registered commands | 2026-12-20: Marked Win+E CLSID registry hook status as unverified in DefaultExplorerStatus/dialog and documented opt-in PowerToys Keyboard Manager direct shortcut remap without changing folder or drive preferences. |
| BL-034 | P1 | bug | ui | S | done | Allow New Text File during unrelated transfers | 2026-12-20: Unblocked New Text File during unrelated transfers via conflict-aware directory checks. |
| BL-033 | P1 | bug | ui | S | done | Align Duplicate and Multi-Rename shortcuts with context menus during transfers | 2026-12-20: Aligned Duplicate (Ctrl+D) and Multi-Rename (F2) shortcuts and context menus on identical conflict-aware selection checks. |
| BL-032 | P2 | bug | ui | M | done | Accept independent compression and extraction requests during transfers | 2026-12-20: Unblocked independent ZIP/7z compress and extract requests during transfers via conflict-aware checks and FIFO queuing with live queued count. |
| BL-031 | P1 | bug | ui | M | done | Keep delete and Recycle Bin actions available for unrelated items during transfers | 2026-12-20: Unblocked unrelated Delete, Shift+Delete, Restore, and Restore All during transfers while blocking Empty Recycle Bin when any Recycle Bin op is in flight. |
| BL-030 | P1 | bug | ui | M | done | Allow independent clipboard, picker and drag transfers while another job runs | 2026-12-20: Unblocked independent Cut, Paste, Paste into folder, Copy To, Move To, and drag/drop via conflict-aware eligibility and ops_sta FIFO queuing; scoped cut_paths clearing to completed sources. |
| BL-029 | P1 | bug | ui | M | done | Keep other independent file commands available during background operations | 2026-12-20: Audited all ops_is_busy gates across menus, shortcuts, and dispatch; replaced blanket busy gates with conflict-aware InFlightOpsSnapshot checks while preserving close handling and progress. |
| BL-028 | P1 | bug | ui | M | done | Allow unrelated files and folders to be renamed during transfers | 2026-12-20: Allow unrelated inline renames during active transfers with FileIdentity checks, undo history, and conflict rejection for transfer sources/destinations/ancestors. |
| BL-027 | P1 | bug | ui | M | done | Allow New Folder while a copy or move is running | 2026-12-20: Replaced blanket ops_is_busy check with InFlightOpsSnapshot conflict checks so New Folder completes immediately during unrelated transfers while protecting conflicting paths. |
| BL-003 | P1 | bug | model | L | done | Verify file identity and completion before changing Undo or Redo history | 2026-12-20: Capture and verify FileIdentity on Rename/BatchRename/Move/NewFolder/NewFile undo/redo, preserve exact recycle pairs and shortcut .lnk contents, defer queued ops_sta history transitions until completion, and add regression tests. |
| BL-004 | P1 | bug | ui | L | done | Recover partially applied multi-rename operations | 2026-12-20: Added execute_batch_rename with FileIdentity tracking, reverse-order rollback on mid-batch/temp-hop failure, and unresolved-name reporting; wired into MultiRename and Undo/Redo with regression tests. |
| BL-001 | P1 | bug | fs | M | done | Preserve existing files if archive replacement fails | 2026-12-20: Stage archive writes and ZIP/7z/TAR extractions exclusively with RAII cleanup, enforce non-reparse containment under dest_root, verify FileIdentity before atomic MoveFileExW replace, handle late collisions, and add regression tests. |
| BL-037 | P1 | bug | shell | M | done | Show taskbar Jump Lists when Windows disables recent-item tracking | 2026-12-20: Commit IPropertyStore in set_link_title, fall back to AddUserTasks on AppendCategory E_ACCESSDENIED (Start_TrackDocs=0), verify title persistence and COM commit without masking 0x80070005, and update README.md. |
| BL-018 | P1 | bug | quicklook | M | done | Prevent incomplete HTML and XML tags from freezing Quick Look | 2026-12-20: Emit remaining raw text and terminate on incomplete HTML/XML tags in O(n) to prevent UI thread freeze; added trailing <, unclosed quote, and 256 KiB split-tag tests. |
| BL-002 | P1 | bug | scripts | S | done | Isolate screenshot fixtures from Public Documents | 2026-12-20: Isolated capture-screenshots.py fixtures into a unique private temp Workspace and added sentinel regression test. |
| BL-016 | P2 | ux | ui | S | done | Default delete confirmations to Yes and restore pane focus after dialogs or reactivation | 2026-12-18: Defaulted delete confirmations to Yes and restored last focused child (or active list) on reactivation and after modal dialogs. |
