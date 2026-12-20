"""Capture clean Light Mode and Dark Mode screenshots of LightCommander."""

from __future__ import annotations

import contextlib
import ctypes
import json
import os
import shutil
import subprocess
import tempfile
import time
from collections.abc import Iterator
from ctypes import wintypes
from pathlib import Path

from PIL import Image

REPO_ROOT = Path(__file__).resolve().parent.parent
EXE_PATH = REPO_ROOT / "target" / "release" / "lightcommander.exe"
OUT_DIR = REPO_ROOT / "docs" / "screenshots"

WM_CLOSE = 0x0010
PW_RENDERFULLCONTENT = 0x00000002
DWMWA_EXTENDED_FRAME_BOUNDS = 9
DIB_RGB_COLORS = 0
BI_RGB = 0


class BITMAPINFOHEADER(ctypes.Structure):
    _fields_ = [
        ("biSize", wintypes.DWORD),
        ("biWidth", wintypes.LONG),
        ("biHeight", wintypes.LONG),
        ("biPlanes", wintypes.WORD),
        ("biBitCount", wintypes.WORD),
        ("biCompression", wintypes.DWORD),
        ("biSizeImage", wintypes.DWORD),
        ("biXPelsPerMeter", wintypes.LONG),
        ("biYPelsPerMeter", wintypes.LONG),
        ("biClrUsed", wintypes.DWORD),
        ("biClrImportant", wintypes.DWORD),
    ]


class BITMAPINFO(ctypes.Structure):
    _fields_ = [
        ("bmiHeader", BITMAPINFOHEADER),
        ("bmiColors", wintypes.DWORD * 3),
    ]


user32 = ctypes.windll.user32
gdi32 = ctypes.windll.gdi32
dwmapi = ctypes.windll.dwmapi

try:
    user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
except Exception:
    pass


def populate_showcase_workspace(workspace_dir: Path) -> None:
    workspace_dir.mkdir(parents=False, exist_ok=False)
    for sub in ("assets", "docs", "releases", "scripts", "src"):
        (workspace_dir / sub).mkdir(parents=True, exist_ok=True)

    (workspace_dir / "docs" / "architecture.md").write_text(
        "# Architecture\n\nNative Win32 virtualized browser design.\n",
        encoding="utf-8",
    )
    (workspace_dir / "docs" / "shortcuts.md").write_text(
        "# Shortcuts\n\nCtrl+T, Ctrl+W, Ctrl+L, F2, Delete.\n",
        encoding="utf-8",
    )
    (workspace_dir / "src" / "main.rs").write_text(
        "fn main() {\n    println!(\"LightCommander\");\n}\n",
        encoding="utf-8",
    )

    sample_files: dict[str, str] = {
        "README.md": (
            "# LightCommander\n\n"
            "Portable, self-contained Windows 11 native Win32 file browser written in Rust.\n"
        ),
        "Cargo.toml": (
            "[package]\nname = \"lightcommander\"\nversion = \"0.2.0\"\nedition = \"2024\"\n"
        ),
        "architecture.md": "# Architecture Overview\n\nLock-free directory enumeration.\n",
        "changelog.md": "# Changelog\n\n## v0.2.0\n- Instant ListView rendering\n",
        "config.json": "{\n  \"channel\": \"stable\",\n  \"nav_pane_visible\": true\n}\n",
        "release-notes.txt": "LightCommander v0.2.0 release verification notes.\n",
        "benchmark.csv": "folder,entries,first_paint_ms\nworkspace,10000,14.2\n",
    }
    for name, body in sample_files.items():
        (workspace_dir / name).write_text(body, encoding="utf-8")

    ico_path = REPO_ROOT / "resources" / "lightcommander.ico"
    png_path = workspace_dir / "app-icon.png"
    with Image.open(ico_path) as ico:
        ico.convert("RGBA").resize((256, 256), Image.Resampling.LANCZOS).save(png_path)


def write_showcase_settings(settings_path: Path, workspace_dir: Path) -> None:
    payload = {
        "version": 1,
        "pins": [
            {"label": "Workspace", "path": str(workspace_dir)},
            {"label": "src", "path": str(workspace_dir / "src")},
            {"label": "docs", "path": str(workspace_dir / "docs")},
            {"label": "assets", "path": str(workspace_dir / "assets")},
            {"label": "releases", "path": str(workspace_dir / "releases")},
        ],
        "pins_seeded": True,
        "nav_pane_visible": True,
        "nav_pane_width_dip": 210,
        "compact_rows": False,
        "show_hidden": False,
    }
    settings_path.write_text(json.dumps(payload, indent=2), encoding="utf-8")


@contextlib.contextmanager
def showcase_session(base_dir: Path | None = None) -> Iterator[tuple[Path, Path]]:
    """Create a unique private temporary workspace and clean up only owned fixtures."""
    root_kwargs: dict[str, str] = {"prefix": "lc_shots_"}
    if base_dir is not None:
        root_kwargs["dir"] = str(base_dir)
    tmp_dir = Path(tempfile.mkdtemp(**root_kwargs))
    workspace_dir = tmp_dir / "Workspace"
    settings_path = tmp_dir / "settings.json"
    try:
        populate_showcase_workspace(workspace_dir)
        write_showcase_settings(settings_path, workspace_dir)
        yield workspace_dir, settings_path
    finally:
        shutil.rmtree(tmp_dir, ignore_errors=True)


def find_main_hwnd_for_pid(pid: int, timeout_s: float = 10.0) -> int:
    deadline = time.monotonic() + timeout_s
    found: list[int] = []

    enum_proc_t = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)

    def callback(hwnd: int, _lp: int) -> bool:
        if not user32.IsWindowVisible(hwnd):
            return True
        proc_id = wintypes.DWORD(0)
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(proc_id))
        if proc_id.value != pid:
            return True
        cls = ctypes.create_unicode_buffer(128)
        user32.GetClassNameW(hwnd, cls, 128)
        if cls.value == "LightCommanderMainWnd":
            found.append(hwnd)
            return False
        return True

    cb = enum_proc_t(callback)
    while time.monotonic() < deadline:
        found.clear()
        user32.EnumWindows(cb, 0)
        if found:
            return found[0]
        time.sleep(0.05)
    raise RuntimeError(f"Timed out waiting for LightCommanderMainWnd (pid={pid})")


def capture_window(hwnd: int, out_path: Path) -> None:
    win_rc = wintypes.RECT()
    if not user32.GetWindowRect(hwnd, ctypes.byref(win_rc)):
        raise ctypes.WinError()

    w = win_rc.right - win_rc.left
    h = win_rc.bottom - win_rc.top
    if w <= 0 or h <= 0:
        raise RuntimeError(f"Invalid window dimensions: {w}x{h}")

    screen_dc = user32.GetDC(0)
    mem_dc = gdi32.CreateCompatibleDC(screen_dc)
    bmi = BITMAPINFO()
    bmi.bmiHeader.biSize = ctypes.sizeof(BITMAPINFOHEADER)
    bmi.bmiHeader.biWidth = w
    bmi.bmiHeader.biHeight = -h
    bmi.bmiHeader.biPlanes = 1
    bmi.bmiHeader.biBitCount = 32
    bmi.bmiHeader.biCompression = BI_RGB

    bits = ctypes.c_void_p()
    hbmp = gdi32.CreateDIBSection(
        mem_dc, ctypes.byref(bmi), DIB_RGB_COLORS, ctypes.byref(bits), None, 0
    )
    if not hbmp:
        gdi32.DeleteDC(mem_dc)
        user32.ReleaseDC(0, screen_dc)
        raise ctypes.WinError()

    old_bmp = gdi32.SelectObject(mem_dc, hbmp)
    try:
        ok = user32.PrintWindow(hwnd, mem_dc, PW_RENDERFULLCONTENT)
        if not ok:
            raise RuntimeError("PrintWindow failed")
        raw = ctypes.string_at(bits.value, w * h * 4)
    finally:
        gdi32.SelectObject(mem_dc, old_bmp)
        gdi32.DeleteObject(hbmp)
        gdi32.DeleteDC(mem_dc)
        user32.ReleaseDC(0, screen_dc)

    img = Image.frombuffer("RGBA", (w, h), raw, "raw", "BGRA", 0, 1).convert("RGB")

    ext_rc = wintypes.RECT()
    hr = dwmapi.DwmGetWindowAttribute(
        hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, ctypes.byref(ext_rc), ctypes.sizeof(ext_rc)
    )
    if hr == 0:
        left = max(0, ext_rc.left - win_rc.left)
        top = max(0, ext_rc.top - win_rc.top)
        right = min(w, ext_rc.right - win_rc.left)
        bottom = min(h, ext_rc.bottom - win_rc.top)
        if right > left and bottom > top:
            img = img.crop((left, top, right, bottom))

    out_path.parent.mkdir(parents=True, exist_ok=True)
    img.save(out_path, format="PNG", optimize=True)


def run_shot(
    theme: str,
    select_name: str,
    extra_tab: str,
    out_name: str,
    settings_path: Path,
    workspace_dir: Path,
) -> None:
    args = [
        str(EXE_PATH),
        "--test-theme",
        theme,
        "--test-size",
        "1160x680",
        "--test-settings",
        str(settings_path),
        "--select",
        str(workspace_dir / select_name),
        "--bench-action",
        f"newtab:{workspace_dir / extra_tab}",
        "--bench-action",
        "switchtab:0",
    ]
    proc = subprocess.Popen(args)
    try:
        hwnd = find_main_hwnd_for_pid(proc.pid)
        time.sleep(1.5)
        capture_window(hwnd, OUT_DIR / out_name)
        user32.PostMessageW(hwnd, WM_CLOSE, 0, 0)
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.terminate()
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=5)


def main() -> None:
    if not EXE_PATH.exists():
        raise FileNotFoundError(f"Release binary not found: {EXE_PATH}")

    with showcase_session() as (workspace_dir, settings_path):
        run_shot("light", "README.md", "docs", "light-mode.png", settings_path, workspace_dir)
        run_shot("dark", "Cargo.toml", "src", "dark-mode.png", settings_path, workspace_dir)
        print("Captured light-mode.png and dark-mode.png")


if __name__ == "__main__":
    main()
