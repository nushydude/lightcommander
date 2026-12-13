# LightCommander

Portable, self-contained Windows 11 x64 native Win32 file browser written in Rust (`edition = "2024"`, `windows = "0.62"`). Designed for predictable low memory usage, sub-second large-folder usability, non-blocking I/O, first-class **LightPad** and **LightFrame** integration, and native self-updating without relying on Windows File Explorer.

## Screenshots

### Light Mode

![LightCommander Light Mode](docs/screenshots/light-mode.png)

### Dark Mode

![LightCommander Dark Mode](docs/screenshots/dark-mode.png)

## Download

Download the latest portable Windows x64 executable from the [Releases page](https://github.com/nushydude/lightcommander/releases) and place it in any folder. No installer is required; LightCommander checks for updates automatically in the background and upgrades in place via SHA-256 verified WinHTTP downloads. Settings persist under `%LocalAppData%\LightCommander\settings.json` with `Local\LightCommander.SettingsLock` field-level merge, a 256 KiB cap, and automatic `.corrupt` backup recovery.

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
```

- Opening a directory navigates directly into it; opening or `--select`ing a file opens its parent folder and reveals/selects the entry.
- Extended-length Win32 paths (`>260` characters) use `\\?\` / `\\?\UNC\` internally while displaying normalized readable paths in the UI.
- Shell URLs, Alternate Data Streams (`:stream`), unexpanded `%ENV%` strings, and device paths (`\\.\`) are rejected.

## Companion App Integrations (Self-Contained, No Explorer Dependency)

- **LightPad** (`More -> LightPad settings…`): Automatically detected in sibling folders, `%LocalAppData%\Lightpad`, or per-user registry (or manually located/disabled). Text, Markdown, JSON, source code, and configuration files open directly in LightPad on `Enter`/double-click or via the context menu (`Open in LightPad`).
- **LightFrame** (`More -> LightFrame settings…`): Automatically detected in sibling folders, `%LocalAppData%\LightFrame`, `%ProgramFiles%\LightFrame`, or uninstall metadata (or manually located/disabled). Image formats (JPEG, PNG, WebP, GIF, BMP, TIFF, HEIC/HEIF, AVIF, JXL, SVG, RAW) and folders open directly in LightFrame via `Enter`/double-click or context menu (`Open in LightFrame` / `Open folder in LightFrame`).
- **Everything** (`More -> Everything settings…`, `Ctrl+Shift+F`): Lazy-discovered on demand (zero work at launch) and configurable between Auto, Custom executable, or Disabled.
- **Native Properties (`Alt+Enter`)**: Self-contained themed Properties dialog showing metadata, timestamps, attributes, reparse status, non-following folder size calculation, clipboard path copy, and quick launch into LightPad/LightFrame—never opening Windows File Explorer.

## Automatic Updates

- **Deferred startup check**: Checks GitHub Releases (`nushydude/lightcommander`) 8 seconds after launch in the background (zero startup cost; skipped during benchmark/test runs).
- **In-chrome update pill & modal dialog**: Displays a green `Update vX.Y.Z` badge in the command bar and opens a themed modal dialog with combined plain-text release notes, `View on GitHub`, `Later`, and `Update & Relaunch`.
- **Verified in-place swap**: Downloads over HTTPS via WinHTTP, verifies SHA-256 via Windows CNG (`BCrypt`), swaps `LightCommander.exe` atomically via `.tmp`/`.old`, and cleans up `.old` on relaunch (`--relaunch`).
- **Release channels (`More`)**: Switch between `Update channel: Stable` and `Update channel: Preview`.

## Keyboard Shortcuts

- **Tabs & Window**: `Ctrl+T` new tab, `Ctrl+W` close tab, `Ctrl+Tab` / `Ctrl+Shift+Tab` cycle tabs, `Ctrl+1..8` select tab, `Ctrl+9` last tab, `Ctrl+N` new window
- **Navigation**: `Alt+Left` / `Backspace` Back, `Alt+Right` Forward, `Alt+Up` Up, `F5` Refresh, `Ctrl+L` / `Alt+D` Address edit, `Ctrl+F` / `F3` Filter box, `Esc` Cancel pending load / Close drawer / Clear filter
- **Layout & Menus**: `Alt+N` Navigation pane / drawer toggle, `Alt+M` More menu, `F6` / `Shift+F6` cycle regions, `Shift+F10` context menu, `Ctrl+Shift+Left/Right` resize tree splitter
- **File Operations & Tools**: `Ctrl+Shift+N` New folder, `F2` Rename (stem selection), `Ctrl+X` Cut, `Ctrl+C` Copy, `Ctrl+V` Paste, `Delete` Recycle Bin delete, `Shift+Delete` Confirmed permanent delete (no junction traversal), `Ctrl+Shift+C` Copy as path, `Alt+Enter` Native Properties, `Ctrl+Shift+F` Open folder in Everything

## File Safety

- **Native High-Speed Copy/Move (`src/shell/transfer.rs`)**: Streams files directly over buffered `CreateFileW` / `ReadFile` / `WriteFile` I/O (`4 MiB` sequential buffer + extent pre-allocation + O(1) same-volume `MoveFileExW` renames) with a self-contained themed progress window featuring live throughput, ETA, **Pause/Resume**, **Cancel** (cleanly deleting partial targets), and interactive file conflict resolution (`Replace`, `Keep both`, `Skip`, `Cancel`, apply-to-all)—never opening Windows Explorer copy dialogs.
- **No silent permanent delete**: `Delete` moves items to the Windows Recycle Bin via `IFileOperation` (`FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOFX_ADDUNDORECORD`), checking `NoRecycleFiles` and volume `NukeOnDelete` policies before dispatch. If recycling is unavailable or `Shift+Delete` is pressed, LightCommander prompts explicitly (with `No` focused by default) before deleting directly.
- **No recursive junction/symlink traversal**: Reparse points and junctions are removed as single links via `RemoveDirectoryW` without descending into targets.
- **Inline safety**: `New folder` uses `CreateDirectoryW` atomic creation; `Rename` captures `FileIdentity` before opening the inline editor and rejects replaced targets or collisions before moving.
