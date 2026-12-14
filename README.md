# LightCommander

Portable, self-contained Windows 11 x64 native Win32 file browser written in Rust (`edition = "2024"`, `windows = "0.62"`). Designed for predictable low memory usage, sub-second large-folder usability, non-blocking I/O, first-class **LightPad** and **LightFrame** integration, and native self-updating without relying on Windows File Explorer.

## Screenshots

### Light Mode

![LightCommander Light Mode](docs/screenshots/light-mode.png)

### Dark Mode

![LightCommander Dark Mode](docs/screenshots/dark-mode.png)

## Download

Download the latest portable Windows x64 executable from the [Releases page](https://github.com/nushydude/lightcommander/releases) and place it in any folder. No installer is required; LightCommander checks for updates automatically in the background and upgrades in place via SHA-256 verified WinHTTP downloads. Settings persist under `%LocalAppData%\LightCommander\settings.json` with `Local\LightCommander.SettingsLock` field-level merge, a 256 KiB cap (a larger file is left unchanged), and automatic `.corrupt` backup recovery.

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

- **LightPad** (`More -> LightPad settings…`): Automatically detected in sibling folders, `%LocalAppData%\Lightpad`, or per-user registry (or manually located/disabled). Text, Markdown, JSON, source code, and configuration files open directly in LightPad on `Enter`/double-click or via the context menu (`Open in LightPad`).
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
- **Tab Productivity**: Drag tabs to reorder, `Ctrl+Shift+T` reopen closed tab (up to 10, falling back to the nearest existing ancestor if removed), `Ctrl+Shift+D` duplicate active tab (cloning sort, filter, hidden toggle, and focus), middle-click any tab to close or any breadcrumb segment to open in a background tab.
- **Per-Folder Remembered Sort (`Sort` / `View` menus)**: Remember custom sort column and direction per folder (`folder_sorts`, capped at 64 entries) or reset back to `default_sort`.
- **Folder views (`View` menu)**: Details, List, Small icons, and Thumbnails. The choice is one window setting (`view_mode`), saved with the other layout fields. Thumbnails are a fixed 96 px WIC decode of common raster images (JPEG, PNG, GIF, BMP, TIFF, WebP, HEIC, AVIF), capped at 48 slots and 32 MiB per file, and they never use the shell thumbnail cache.
- **Pinned folders**: Each pinned row shows a pin. Click the pin to unpin it. The taskbar jump list keeps Pinned folders, Drives, and known folders in separate categories, and each pin has an Unpin task. Removing the pinned destination from the jump list unpins it in the app as well.
- **This PC**: Displays a Windows 11–style `Devices and drives` tile grid with extra-large shell drive icons, capacity bars, and 3-significant-digit free/total space text. Removable drives and USB disks can be ejected from the tile or the context menu, after a confirmation whose default is No. The Windows drive is never ejected. Capacity and eject checks run off the UI thread.
- **Context Menu Tools & Batch Rename**: `Open with…`, `Copy relative path` (repo-root or current-folder anchored), `Open terminal here` (`wt.exe` / PowerShell / cmd), `Show in File Explorer` (`/select`), slow-clicking an already-selected item or pressing `F2` for inline rename, and `Tab` / `Shift+Tab` to commit and advance directly to the next or previous item.

## Keyboard Shortcuts

- **Tabs & Window**: `Ctrl+T` new tab (opens at `This PC`), `Ctrl+Shift+T` reopen closed tab, `Ctrl+Shift+D` duplicate tab, `Ctrl+W` close tab, `Ctrl+Tab` / `Ctrl+Shift+Tab` cycle tabs, `Ctrl+1..8` select tab, `Ctrl+9` last tab, `Ctrl+N` new window, drag tabs to reorder, middle-click tab to close
- **Navigation**: `Ctrl+K` Instant Folder Picker, `Alt+Left` / `Backspace` Back, `Alt+Right` Forward, `Alt+Up` Up, `F5` Refresh (in-place, preserving selection, filter, and Forward history), `Ctrl+L` / `Alt+D` Address edit, `Ctrl+F` / `F3` Filter box, `Esc` Cancel pending load / Close drawer / Clear filter, middle-click breadcrumb segment to open in background tab
- **Layout & Menus**: `Alt+N` Navigation pane / drawer toggle, `Alt+M` More menu, `F6` / `Shift+F6` cycle regions, `Shift+F10` context menu, `Ctrl+Shift+Left/Right` resize tree splitter
- **File Operations & Tools**: `Ctrl+Shift+N` New folder, `F2` or slow-click selected item Rename (stem selection; `Tab` / `Shift+Tab` commits and advances), `Ctrl+X` Cut, `Ctrl+C` Copy, `Ctrl+V` Paste, `Ctrl+Shift+M` Move selected to…, `Delete` Recycle Bin delete, `Shift+Delete` Confirmed permanent delete (off-UI async STA worker, no junction traversal), `Ctrl+Shift+C` Copy as path, `Alt+Enter` Native Properties, `Ctrl+Shift+F` Open folder in Everything

## File Safety

- **Native High-Speed Copy/Move (`src/shell/transfer.rs`)**: Streams files directly over buffered `CreateFileW` / `ReadFile` / `WriteFile` I/O (`4 MiB` sequential buffer + extent pre-allocation + O(1) same-volume `MoveFileExW` renames) with a self-contained themed progress window featuring live throughput, ETA, **Pause/Resume**, **Cancel** (cleanly deleting partial targets), and interactive file conflict resolution (`Replace`, `Keep both`, `Skip`, `Cancel`, apply-to-all)—never opening Windows Explorer copy dialogs.
- **Atomic Staged Replace & Strict Move Safety**: Replacing an existing file stages into a hidden temp file beside the target before atomic replacement, preserving original content and metadata on failure or cancellation. Cross-volume or recursive moves never remove source items unless every item completed cleanly (`should_acknowledge_ole_move`), and Move/Copy destination actions re-verify `FileIdentity` before dispatch.
- **No silent permanent delete**: `Delete` moves items to the Windows Recycle Bin via `IFileOperation` (`FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOFX_ADDUNDORECORD`), checking `NoRecycleFiles` and volume `NukeOnDelete` policies before dispatch. If recycling is unavailable or `Shift+Delete` is pressed, LightCommander prompts explicitly (with `No` focused by default) before dispatching asynchronous `PermanentDelete` on the STA worker thread.
- **No recursive junction/symlink traversal**: Reparse points and junctions are removed as single links via `RemoveDirectoryW` without descending into targets.
- **Inline safety**: `New folder` uses `CreateDirectoryW` atomic creation; `Rename` captures `FileIdentity` before opening the inline editor and rejects replaced targets or collisions before moving.
