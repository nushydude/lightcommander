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
| BL-005 | P2 | bug | fs | L | open | Keep archive Copy, Open and Quick Look distinct through password retries | AUD-004 · src/ui/window.rs 6782, 7783, 13184 and src/fs/archive.rs 559–715. Move extraction off the UI thread, retain full selection and isolate clipboard files across windows and same-stem members. |
| BL-006 | P2 | perf | ui | M | open | Move slow breadcrumb and folder recovery probes off the UI thread | AUD-005 · src/ui/window.rs 3248, 8373, 10772 and src/fs/watcher.rs 153. Test slow folder lookup, watcher retirement, cancellation and access to more than 40 siblings. |
| BL-007 | P2 | perf | model | M | open | Budget both base and result views in inactive recursive searches | AUD-006 · src/model/tab.rs 341 and src/ui/window.rs 3976, 4516, 11380. Verify the 16 MiB cache policy when switching tabs before and after search completion, including restoration after eviction. |
| BL-008 | P2 | ux | ui | M | open | Keep the active tab visible when the strip overflows | AUD-010 · src/ui/chrome.rs 165–220. Include gaps in width calculations and reveal the active tab. Test the last tab at 540 px with three tabs and 1080 px with six or twelve at 96 DPI. |
| BL-009 | P2 | perf | ui | S | open | Profile expensive cached filters before changing scheduling | AUD-007 · src/ui/window.rs 11494–11557. Stress regex, large selections and near-cap folders. Measure WM_NULL and actual paint. Preserve fast simple filters and offload expensive work only if warranted. |
| BL-010 | P2 | perf | quicklook | M | open | Bound Quick Look work and guard publication of the latest preview | AUD-008 · src/ui/quicklook.rs 1303–1384, 1537–1569. Cover ordinary previews and PDF, rapid stepping, late results, worker count and peak private bytes. |
| BL-017 | P2 | feature | quicklook | L | open | Bring Spacebar Quick Look Markdown rendering up to LightPad quality | src/ui/quicklook.rs sync_text_view and src/ui/quicklook_render.rs:172-330 vs LightPad src/markdown_preview.rs and ADR 0003. Both stream RichEdit RTF. Replace line and delimiter scanning with structured parsing (consider pulldown-cmark). Preserve soft wraps, nested lists and emphasis, task boxes and strikethrough. Render aligned tables with styled cells, shaded code and quotes, and width-aware rules. Support local heading jumps without appending URLs to labels. Compare a shared README fixture in both themes at narrow and wide widths, test generated RTF and navigation, and retain raw mode, 256 KB truncation and responsive stepping (BL-010). |
| BL-019 | P2 | bug | quicklook | S | open | Route supported document extensions to their Quick Look renderers | Compare src/ui/quicklook.rs classify_quicklook_kind with src/ui/quicklook_render.rs classify_text_format. XHTML, XAML, csproj, vcxproj, plist, RSS, Atom, config, manifest, resx, mdown and mkd fall through to Other before formatting. Test both stages together including uppercase names. Handle binary plists safely and explicitly decide SVG thumbnail vs XML fallback without changing companion associations. |
| BL-020 | P2 | bug | quicklook | M | open | Preserve JSON member order, duplicate keys and numeric literals in rendered previews | src/ui/quicklook_render.rs render_json_body and write_json_value. Parsing into serde_json::Value collapses repeated names, can sort keys and normalizes numbers. Format from source tokens. Test z before a, repeated keys, 1.2300 and integers beyond u64. Keep JSONC comments and truncated input readable. |
| BL-021 | P2 | bug | quicklook | M | open | Keep HTML table cells, numbered lists and image descriptions readable | src/ui/quicklook_render.rs render_html_body. Adjacent td or th values run together, ol items become bullets and img alt text disappears. Test adjacent numeric cells, ordered and nested lists and alt-only content. Preserve visible boundaries at narrow widths without executing scripts or loading external resources. |
| BL-022 | P2 | bug | quicklook | M | open | Preserve significant whitespace and mixed content in XML previews | src/ui/quicklook_render.rs render_xml_body trims text and inserts breaks around inline elements. Test <p>Hello <b>world</b>!</p>, xml:space preserve, whitespace-only values and CDATA. Keep mixed text intact while retaining indentation for element-only content. |
| BL-023 | P2 | bug | quicklook | M | open | Avoid corrupt characters and misleading encoding labels in text previews | src/ui/quicklook.rs decode_text_preview and build_quicklook_payload. Lossy UTF-8 decoding labels legacy bytes as UTF-8 and the byte cap can split valid Unicode. Test Windows-1252 punctuation, UTF-8 emoji and UTF-16 surrogate pairs across 256 KB. Trim only incomplete trailing units at the cap, disclose uncertain decoding and retain binary detection. |
| BL-024 | P2 | bug | quicklook | M | open | Composite transparent images against the Quick Look background | src/fs/thumbs.rs decode_image_preview_with_factory returns premultiplied PBGRA. src/ui/quicklook.rs copies it to a bitmap and uses SRCCOPY without blending. Test transparent PNG and ICO with soft edges on light and dark canvases in fit and zoom modes. Verify no black fill or dark fringes and preserve opaque photos and PDF rendering. |
| BL-036 | P2 | feature | ui | M | open | Support drag-and-drop reordering and folder pinning in the sidebar Pinned section | src/ui/treeview.rs, src/ui/window.rs (handle_treeview_notify, tv_dt, persist_pins, move_pin), src/shell/dnd.rs (SimpleDropTarget). Handle TVN_BEGINDRAGW for TreeNodeKind::Pin (ignoring the right-edge unpin glyph) with SetCapture, TVM_SETINSERTMARK/TVM_SETINSERTMARKCOLOR feedback, Escape/right-click/capture-loss cancel, and pure reorder index math (mirroring compute_tab_reorder) persisting via persist_pins without starting a shell file Move. Extend the TreeView IDropTarget to distinguish dropping folders onto PinnedHeader or pin gaps (pin/reorder at slot with DROPEFFECT_LINK) vs dropping onto a pin row body (existing file copy/move/link with TVGN_DROPHILITE). Avoid blocking disk probes on DragOver, update README.md, and test reorder index math, duplicate-folder drops, non-folder rejection, and pin persistence/jump-list sync. |
| BL-011 | P3 | feature | ui | M | open | Explore a searchable command and shortcut reference | src/ui/window.rs and src/model/picker.rs. Surface Quick Look, filters and selection commands on demand with current shortcuts and eligibility. |
| BL-012 | P3 | feature | ui | M | open | Explore bounded session history for recent operation results | src/ui/window.rs 7154–7238. Reopen outcomes and reveal successful targets after queued batches. Keep paths in memory only and cap retained detail. |
| BL-013 | P3 | ux | ui | S | open | Check keyboard and screen-reader access to custom controls | src/ui/chrome.rs and src/ui/this_pc_view.rs. Inspect names, roles, selected state and actions on tabs, breadcrumbs and drive tiles at narrow widths and high DPI. |
| BL-014 | P3 | perf | fs | S | open | Measure peak memory before archive listing limits apply | src/fs/archive.rs 370–491 and src/jobs/mod.rs 2197. Profile wide synthetic archives before deciding whether to stream or cap intermediate collections. |
| BL-015 | P3 | cleanup | docs | S | open | Align thumbnail documentation with current cache behavior | README.md, ARCHITECTURE.md and src/fs/thumbs.rs 28–31, 349–380. Document actual slot limits and shell thumbnail use. |
| BL-025 | P3 | bug | quicklook | S | open | Distinguish preview bitmap zoom from original image size | src/ui/quicklook.rs build_quicklook_payload and zoom_actual_size. Z advertises 1:1 even for a 1400 by 900 bounded decode or 512 px shell thumbnail. Show when zoom refers to reduced preview pixels and retain original dimensions where known. Test a 6000 by 4000 JPEG, a small PNG and a shell fallback without raising decode limits. |

## Completed

| ID | Priority | Category | Area | Effort | Status | Title | Closed / Notes |
|---|---|---|---|---|---|---|---|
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
