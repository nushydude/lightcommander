<div align="center">

# ⚡ LightCommander

**The blazing-fast, tabbed file browser for Windows 11 — one tiny portable `.exe`, zero installer, zero bloat.**

[![Latest release](https://img.shields.io/github/v/release/nushydude/lightcommander?style=for-the-badge&color=2ea043)](https://github.com/nushydude/lightcommander/releases/latest)
![Platform](https://img.shields.io/badge/Windows%2011-x64-0078D4?style=for-the-badge&logo=windows11&logoColor=white)
![Built with Rust](https://img.shields.io/badge/Built%20with-Rust-DEA584?style=for-the-badge&logo=rust&logoColor=black)
[![License](https://img.shields.io/github/license/nushydude/lightcommander?style=for-the-badge)](LICENSE)

[**⬇️ Download the latest release**](https://github.com/nushydude/lightcommander/releases/latest)

<img src="docs/screenshots/dark-mode.png" alt="LightCommander in dark mode" width="860">

</div>

## Why LightCommander?

Windows File Explorer is everywhere, but it can feel slow, heavy, and cluttered. LightCommander is a native Win32 file browser written in Rust that stays fast and gets out of your way.

- 🚀 **Instant** — huge folders feel usable in under a second, and the UI never freezes on disk I/O.
- 🪶 **Featherweight & portable** — a single ~5 MB executable. Drop it in any folder and run. No installer, no runtime.
- 🗂️ **Tabs done right** — drag to reorder, reopen closed tabs, duplicate, middle-click to close.
- ⌨️ **Keyboard-first** — `Ctrl+K` Instant Folder Picker jumps anywhere in a keystroke.
- 🛡️ **Safe by design** — Recycle Bin by default, atomic replace, and no silent permanent deletes.
- 🔄 **Self-updating** — SHA-256 verified in-place updates with Stable and Preview channels.
- 🌗 **Light & dark themes** — a clean, native Windows 11 look, with Per-Monitor V2 DPI support.
- 🧩 **Plays well with friends** — opens text in **LightPad**, images in **LightFrame**, and searches with **Everything**.

## Screenshots

| Light mode | Dark mode |
|:---:|:---:|
| ![LightCommander Light Mode](docs/screenshots/light-mode.png) | ![LightCommander Dark Mode](docs/screenshots/dark-mode.png) |

## Quick Start

1. Grab `LightCommander.exe` from the [Releases page](https://github.com/nushydude/lightcommander/releases/latest).
2. Put it anywhere and double-click it.
3. Press `Ctrl+K` to jump to any folder, `Ctrl+T` for a new tab, and `Space` to Quick Look a file.

Want it to replace Explorer for folders? See [Default File Explorer](#default-file-explorer-per-user-reversible) — it is per-user and fully reversible.

## Highlights

| | |
|---|---|
| **Instant Folder Picker** | Rank open tabs, pins, recents and typed paths; `Ctrl+Enter` opens in a new tab. |
| **Quick Look** | Preview images, PDFs, video and rendered documents without leaving the list. Items inside archives are previewed up to 512 MB; open or extract larger ones instead. `Tab` and `Shift+Tab` move between the buttons, and `Enter` presses one; the transfer window works the same way. |
| **Archives** | Browse and extract zip, 7z, tar and tar.gz natively, with password support for zip and 7z. Names Windows does not allow are renamed, and anything left out is listed in the summary. Compressing to zip or 7z includes OneDrive files (downloading them if needed) and never follows links. |
| **This PC** | A Windows 11-style drive tile grid with capacity bars and safe eject. |
| **Native high-speed copy/move** | Live throughput, ETA, pause/resume and conflict resolution. |
| **Views** | Details, List, Small icons and Thumbnails, remembered per folder. |

> The sections below are the full technical reference. Screenshots show an earlier build; the UI continues to evolve.
## Download

Download the latest portable Windows x64 executable from the [Releases page](https://github.com/nushydude/lightcommander/releases) and place it in any folder. No installer is required; LightCommander checks for updates automatically in the background and upgrades in place via SHA-256 verified WinHTTP downloads. Settings persist under `%LocalAppData%\LightCommander\settings.json` with a merge per field and per list item between windows (`Local\LightCommander.SettingsLock`), a 256 KiB cap (a larger file is left unchanged), and up to five dated `settings.json.corrupt-…` backups. A damaged value resets only itself.

## Build & Verify

```powershell
node scripts/bump-version.mjs --check
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace -- --test-threads=1
cargo build --release --workspace --locked
```

Output binaries:
- `target\release\lightcommander.exe` (`AsInvoker`, `PerMonitorV2`, `longPathAware`)
- `target\release\lc-bench.exe` (fixture generator & performance benchmark harness)

## Usage

```powershell
LightCommander.exe [directory_or_file]
LightCommander.exe --select <path_to_file>
LightCommander.exe --jump <folder>
LightCommander.exe --jump-pin <folder>
LightCommander.exe --unpin-folder <folder>
```

- Opening a directory navigates directly into it; opening or `--select`ing a file opens its parent folder and reveals/selects the entry.
- `--jump` and `--jump-pin` open a taskbar jump-list destination in an existing window when one is already running. `--unpin-folder` removes that pin from the sidebar without bringing the window forward.
- Extended-length Win32 paths (`>260` characters) use `\\?\` / `\\?\UNC\` internally while displaying normalized readable paths in the UI.
- Shell URLs, Alternate Data Streams (`:stream`), unexpanded `%ENV%` strings, and device paths (`\\.\`) are rejected.

## Companion App Integrations (Self-Contained, No Explorer Dependency)

- **LightPad** (`More -> LightPad settings…`): Automatically detected in sibling folders, `%LocalAppData%\Lightpad`, or per-user registry (or manually located/disabled). Text, Markdown, JSON, source code, and configuration files open directly in LightPad on `Enter`/double-click or via the context menu (`Open in LightPad`). `.bat` and `.cmd` scripts run instead; use `Open in LightPad` to edit them, and `Run` or `Run as administrator` in the context menu to start them. Scripts opened from inside an archive still open in LightPad when it is available.
- **LightFrame** (`More -> LightFrame settings…`): Automatically detected in sibling folders, `%LocalAppData%\LightFrame`, `%ProgramFiles%\LightFrame`, or uninstall metadata (or manually located/disabled). Image formats (JPEG, PNG, WebP, GIF, BMP, TIFF, HEIC/HEIF, AVIF, JXL, SVG, RAW) and folders open directly in LightFrame via `Enter`/double-click or context menu (`Open in LightFrame` / `Open folder in LightFrame`).
- **Everything** (`More -> Everything settings…`, `Ctrl+Shift+F`): Lazy-discovered on demand (zero work at launch) and configurable between Auto, Custom executable, or Disabled.
- **Native Properties (`Alt+Enter`)**: Self-contained themed Properties dialog showing metadata, timestamps, attributes, reparse status, non-following folder size calculation, clipboard path copy, and quick launch into LightPad/LightFrame—never opening Windows File Explorer.

## Default File Explorer (Per-User, Reversible)

- **In-app dialog (`More -> Default File Explorer…`)**: Registers LightCommander per-user under `HKCU\Software\Classes` for folders (`Directory`), drives (`Drive`), and optionally `Win+E`, saves a pre-change rollback snapshot to `%LocalAppData%\LightCommander\default-explorer-backup.json`, and lets you choose whether external opens reuse an existing window as a new tab.
- **CLI flags**:
  - `LightCommander.exe --register-default-explorer` (add `--no-win-e` to keep Windows Explorer on `Win+E`)
  - `LightCommander.exe --restore-default-explorer` (add `--force` to clean overrides even without a backup file)
  - `LightCommander.exe --shell-open [target]` (handles shell invocations, falling back to `explorer.exe` for virtual shell folders such as Control Panel or Recycle Bin)
- **Standalone PowerShell scripts** (work even if the executable was moved or deleted):
  - Set default: `.\scripts\set-default-explorer.ps1` (supports `-ExePath`, `-SkipWinE`, `-Status`)
  - Roll back: `.\scripts\restore-default-explorer.ps1` (supports `-Force`, `-Status`)
- **Windows scope**: Virtual shell locations (Control Panel, Recycle Bin, Network), app Open/Save file dialogs, and apps that explicitly spawn `explorer.exe` remain handled by Windows.

## Automatic Updates

- **Deferred startup check**: Checks GitHub Releases (`nushydude/lightcommander`) 8 seconds after launch in the background (zero startup cost; skipped during benchmark/test runs).
- **In-chrome update pill & modal dialog**: Displays a green `Update vX.Y.Z` badge in the command bar and opens a themed modal dialog with combined plain-text release notes, `View on GitHub`, `Later`, and `Update & Relaunch`.
- **Verified in-place swap**: Downloads over HTTPS via WinHTTP, verifies SHA-256 via Windows CNG (`BCrypt`), swaps `LightCommander.exe` atomically via `.tmp`/`.old`, and cleans up `.old` on relaunch (`--relaunch`).
- **Release channels (`More`)**: Switch between `Update channel: Stable` and `Update channel: Preview`.

## Productivity & Navigation Features

- **Instant Folder Picker (`Ctrl+K`, `Ctrl+Shift+M`, `Copy to…`)**: Zero-I/O modal palette ranking open tabs, pinned folders, current directory ancestors & child folders, recent transfer destinations, and typed paths. `Enter` jumps to an existing tab or navigates in place; `Ctrl+Enter` opens in a new tab. `Move to…` (`Ctrl+Shift+M`) and `Copy to…` re-verify captured `FileIdentity` and dispatch native transfers without altering the active folder, filter, scroll, or clipboard, then surface a **"Show files"** status pill to reveal exact transferred items.
- **Accessibility**: Screen readers announce the toolbar button, menu item or picker row reached with the keyboard, including its state and shortcut. Windows contrast themes are followed for every active, hovered and selected item.
- **Commands & Shortcuts Reference (`Ctrl+Shift+P` / `F1`)**: Searchable in-memory command palette surfacing Quick Look, filters, selection, navigation, view, and file commands with their current shortcuts and live context eligibility.
- **Tab Productivity**: Drag tabs to reorder, `Ctrl+Shift+T` reopen closed tab (up to 10, falling back to the nearest existing ancestor if removed), `Ctrl+Shift+D` duplicate active tab (cloning sort, filter, hidden toggle, and focus), middle-click any tab to close or any breadcrumb segment to open in a background tab.
- **Up to date when you return**: The open folder is checked again when you switch back to LightCommander from another program, also on drives that do not report changes.
- **Offer to open copied folder paths (`…` menu, off by default)**: If the text on the clipboard is the path of a folder when you switch to LightCommander, the status bar offers to open it in a new tab. Network paths such as `\\server\share` are left out, because checking one would sign in to that server.
- **Per-Folder Remembered Sort (`Sort` / `View` menus)**: Remember custom sort column and direction per folder (`folder_sorts`, capped at 64 entries) or reset back to `default_sort`.
- **Folder views (`View` menu)**: Details, List, Small icons, and Thumbnails. The choice is one window setting (`view_mode`), saved with the other layout fields. Thumbnails render at a 128 px edge (capped at 256 in-memory slots): common raster images (JPEG, PNG, GIF, BMP, TIFF, WebP, HEIC, HEIF, AVIF) use WIC decode up to 32 MiB per file, while videos, PDFs, SVGs, ICOs, and WIC fallbacks use `IShellItemImageFactory` shell thumbnails (up to 4 GiB, cache-only for cloud/offline placeholders).
- **Pinned folders**: Each pinned row shows a pin. Click the pin to unpin it, drag pinned rows vertically to reorder them, or drag folders onto the **Pinned** header or between pinned rows to pin/reorder them (dropping onto a pinned row body still copies, moves, or links into that folder). The taskbar jump list keeps Pinned folders, Drives, and known folders in separate categories (falling back to taskbar Jump List Tasks when Windows disables recent-item tracking). Removing a pinned destination from the jump list unpins it in the app as well.
- **This PC**: Displays a Windows 11–style `Devices and drives` tile grid with extra-large shell drive icons, capacity bars, and 3-significant-digit free/total space text. Removable drives and USB disks can be ejected from the tile or the context menu, after a confirmation whose default is No. The Windows drive is never ejected. Capacity and eject checks run off the UI thread.
- **Offline drives and servers**: Opening a shortcut to a folder, reopening a closed tab, and opening LightCommander's Properties or a PDF preview do not wait for an unreachable path. Properties opens at once and fills in its details when they arrive; `Esc` stops opening a shortcut. Every shortcut offers `Open folder in new tab`, since its target is only looked up when chosen.
- **Context Menu Tools & Batch Rename**: `Open with…`, `Copy relative path` (repo-root or current-folder anchored), `Open terminal here` (`wt.exe` / PowerShell / cmd), `Show in File Explorer` (`/select`), slow-clicking an already-selected item or pressing `F2` for inline rename, and `Tab` / `Shift+Tab` to commit and advance directly to the next or previous item. Switching tabs or moving focus also saves the name.

## Keyboard Shortcuts

- **Tabs & Window**: `Ctrl+T` new tab (opens at `This PC`), `Ctrl+Shift+T` reopen closed tab, `Ctrl+Shift+D` duplicate tab, `Ctrl+W` close tab, `Ctrl+Tab` / `Ctrl+Shift+Tab` cycle tabs, `Ctrl+1..8` select tab, `Ctrl+9` last tab, `Ctrl+N` new window, drag tabs to reorder, middle-click tab to close
- **Navigation**: `Ctrl+K` Instant Folder Picker, `Alt+Left` / `Backspace` Back, `Alt+Right` Forward, `Alt+Up` Up, `F5` Refresh (in-place, keeping the list, selection, focus, scroll position, filter and Forward history; `Esc` stops it), `Ctrl+L` / `Alt+D` Address edit, `Ctrl+F` / `F3` Filter box, `Esc` Cancel pending load / Close drawer / Clear filter, middle-click breadcrumb segment to open in background tab
- **Layout & Menus**: `Alt+N` Navigation pane / drawer toggle, `Alt+M` More menu, `F6` / `Shift+F6` cycle regions, `Shift+F10` context menu, `Ctrl+Shift+Left/Right` resize tree splitter
- **File Operations & Tools**: `Ctrl+Shift+N` New folder, `F2` or slow-click selected item Rename (stem selection; `Tab` / `Shift+Tab` commits and advances), `Ctrl+X` Cut, `Ctrl+C` Copy, `Ctrl+V` Paste, `Ctrl+Shift+M` Move selected to…, `Delete` Recycle Bin delete, `Shift+Delete` Confirmed permanent delete (off-UI async STA worker, no junction traversal), `Ctrl+Shift+C` Copy as path, `Alt+Enter` Native Properties, `Ctrl+Shift+F` Open folder in Everything

## File Safety

- **Native High-Speed Copy/Move (`src/shell/transfer.rs`)**: Stages files with `CopyFile2` and renames them into place, so named streams (such as the downloaded-from-the-internet mark), attributes, encryption and sparseness are kept where the destination supports them. A `4 MiB` buffered copy is the fallback, and moves on one drive are O(1) `MoveFileExW` renames. A move to a drive that cannot hold a file's extra streams keeps the source (the internet mark alone does not count). It comes with a self-contained themed progress window featuring live throughput, ETA, **Pause/Resume**, **Cancel** (cleanly deleting partial targets), and interactive file conflict resolution (`Replace`, `Keep both`, `Skip`, `Cancel`, apply-to-all)—never opening Windows Explorer copy dialogs.
- **Atomic Staged Replace & Strict Move Safety**: Replacing an existing file stages into a hidden temp file beside the target before atomic replacement, preserving original content and metadata on failure or cancellation. Cross-volume or recursive moves never remove source items unless every item completed cleanly (`should_acknowledge_ole_move`), and Move/Copy destination actions re-verify `FileIdentity` before dispatch.
- **No silent permanent delete**: `Delete` moves items to the Windows Recycle Bin via `IFileOperation` (`FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOFX_ADDUNDORECORD`), checking `NoRecycleFiles` and volume `NukeOnDelete` policies before dispatch. If recycling is unavailable or `Shift+Delete` is pressed, LightCommander prompts explicitly before dispatching asynchronous `PermanentDelete` on the STA worker thread.
- **Items too large for the Recycle Bin**: These are left in place while the rest of the selection is recycled. LightCommander then names them and asks before deleting them permanently, with `No` focused by default. The same happens when an item's size cannot be checked.
- **No recursive junction/symlink traversal**: Reparse points and junctions are removed as single links via `RemoveDirectoryW` without descending into targets.
- **Inline safety**: `New folder` uses `CreateDirectoryW` atomic creation; `Rename` captures `FileIdentity` before opening the inline editor and rejects replaced targets or collisions before moving. If Windows denies access to some items of an operation, only those are offered for a retry as administrator. An item is left out if it contains, or is inside, something that was skipped, kept, or failed for another reason.
- **Undo keeps what you added**: Undoing `New folder` removes the folder only while it is empty. Undoing a new file or shortcut works only while it is unchanged and its drive has a Recycle Bin. An undo that can no longer succeed is reported and leaves the history, so older steps stay reachable.
- **Undo does what it safely can**: Items that are gone or were replaced are left alone and named, and the rest is undone. A step that fails twice is removed, so older steps stay reachable. Undo and redo wait while a file operation uses the same files.
- **An administrator copy or move clears the undo history**: Windows does not report what it did. Declining the prompt keeps the history.
- **Folder merges cannot be undone**: Merging into a folder that already exists clears the earlier undo and redo steps, because undoing them could move or recycle the files that were there before. A banner says so.
- **Conflict questions ignore stray keys**: File conflicts open on `Skip`, and keys pressed in the first half second are ignored, so typing meant for the file list cannot overwrite a file.
- **Moves to another drive are checked before the source is deleted**: Each copy is written to the disk first, and the source is kept, with a message, if it changed while it was being moved. This makes moving many small files to another drive slower.
- **Problems inside folders are listed**: The operation summary names the files inside copied or moved folders that failed or were skipped, with the reason for each failure (up to 200 names).
- **Crash log**: If something goes wrong inside the app, details are written to `%LocalAppData%\LightCommander\crash.log`. The file stays on your computer and is never sent, but it can contain file names.
