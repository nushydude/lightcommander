use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Write};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, OPEN_EXISTING,
    SetFileAttributesW, SetFileTime,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
};
use windows::Win32::System::Threading::{
    GR_GDIOBJECTS, GR_USEROBJECTS, GetGuiResources, GetProcessHandleCount, GetProcessTimes,
    OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsWindowVisible, SMTO_ABORTIFHUNG, SMTO_BLOCK,
    SendMessageTimeoutW, WM_NULL,
};
use windows::core::{BOOL, HSTRING};

mod launch_test;

const MARKER_FILE: &str = ".lightcommander-fixture-marker.json";

#[derive(Serialize, Deserialize)]
struct FixtureMarker {
    app: String,
    created_unix: u64,
    root: String,
    fixtures: Vec<String>,
}

#[derive(Deserialize)]
struct MetricLine {
    event: String,
    since_start_us: u64,
    tab_id: Option<u64>,
    nav_gen: Option<u64>,
    #[allow(dead_code)]
    count: Option<usize>,
    detail: Option<String>,
}

#[derive(Clone, Copy, Debug, Default)]
struct MemSample {
    private_ws_bytes: u64,
    private_bytes: u64,
    working_set_bytes: u64,
    handles: u32,
    gdi: u32,
    user: u32,
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("Usage: lc-bench <generate|cleanup|stage1-bench> [args...]");
        std::process::exit(2);
    }
    match args[1].as_str() {
        "generate" => {
            let root = args
                .get(2)
                .map(PathBuf::from)
                .unwrap_or_else(default_fixture_root);
            let include_l = args.iter().any(|a| a == "--with-l");
            let include_s_multi = args.iter().any(|a| a == "--with-s-multi");
            if let Err(e) = generate_fixtures(&root, include_l, include_s_multi) {
                eprintln!("generate failed: {e}");
                std::process::exit(1);
            }
            println!("{}", root.display());
        }
        "cleanup" => {
            let Some(root) = args.get(2).map(PathBuf::from) else {
                eprintln!("cleanup requires <root>");
                std::process::exit(2);
            };
            if let Err(e) = cleanup_fixtures(&root) {
                eprintln!("cleanup failed: {e}");
                std::process::exit(1);
            }
            println!("Cleaned {}", root.display());
        }
        "stage1-bench" => {
            let exe = args
                .get(2)
                .filter(|s| !s.starts_with("--"))
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r".\target\release\lightcommander.exe"));
            let fixture_root = args
                .windows(2)
                .find(|w| w[0] == "--fixture-root")
                .map(|w| PathBuf::from(&w[1]));
            if let Err(e) = run_stage1_bench(&exe, fixture_root) {
                eprintln!("stage1-bench failed: {e}");
                std::process::exit(1);
            }
        }
        "bench-10tabs" => {
            let exe = args
                .get(2)
                .filter(|s| !s.starts_with("--"))
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r".\target\release\lightcommander.exe"));
            if let Err(e) = run_ten_tabs_bench(&exe) {
                eprintln!("bench-10tabs failed: {e}");
                std::process::exit(1);
            }
        }
        "full-bench" => {
            let exe = args
                .get(2)
                .filter(|s| !s.starts_with("--"))
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r".\target\release\lightcommander.exe"));
            let fixture_root = args
                .windows(2)
                .find(|w| w[0] == "--fixture-root")
                .map(|w| PathBuf::from(&w[1]));
            let out_dir = args
                .windows(2)
                .find(|w| w[0] == "--out-dir")
                .map(|w| PathBuf::from(&w[1]))
                .unwrap_or_else(|| PathBuf::from("reports"));
            if let Err(e) = run_full_bench(&exe, fixture_root, &out_dir) {
                eprintln!("full-bench failed: {e}");
                std::process::exit(1);
            }
        }
        "explorer-compare" => {
            let exe = args
                .get(2)
                .filter(|s| !s.starts_with("--"))
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r".\target\release\lightcommander.exe"));
            let fixture_root = args
                .windows(2)
                .find(|w| w[0] == "--fixture-root")
                .map(|w| PathBuf::from(&w[1]));
            let out_dir = args
                .windows(2)
                .find(|w| w[0] == "--out-dir")
                .map(|w| PathBuf::from(&w[1]))
                .unwrap_or_else(|| PathBuf::from("reports"));
            if let Err(e) = run_explorer_compare(&exe, fixture_root, &out_dir) {
                eprintln!("explorer-compare failed: {e}");
                std::process::exit(1);
            }
        }
        "launch-test" => {
            let exe = args
                .get(2)
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r".\target\release\lightcommander.exe"));
            if let Err(e) = launch_test::run(&exe) {
                eprintln!("launch-test failed: {e}");
                std::process::exit(1);
            }
        }
        other => {
            eprintln!("Unknown command: {other}");
            std::process::exit(2);
        }
    }
}

/// Settings file for one launched window, in a temporary folder of its own.
///
/// Each launch starts from the default settings, so results do not depend on
/// the user's settings or on an earlier launch. Keep it alive until the window
/// has exited: dropping it deletes the folder.
struct TestSettings {
    dir: PathBuf,
}

impl TestSettings {
    fn new() -> Result<Self, String> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "lc-bench-settings-{}-{ts}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        // Not create_dir_all: an existing folder is not ours to delete.
        fs::create_dir(&dir).map_err(|e| format!("Create bench settings folder: {e}"))?;
        Ok(Self { dir })
    }

    fn path(&self) -> PathBuf {
        self.dir.join("settings.json")
    }
}

impl Drop for TestSettings {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// The only place that builds a LightCommander command line, so that no launch
/// can use the user's real settings file.
fn lc_command(
    exe: &Path,
    target: impl AsRef<OsStr>,
    metrics_file: &Path,
    settings: &TestSettings,
) -> Command {
    let mut cmd = Command::new(exe);
    cmd.arg(target)
        .arg("--metrics-out")
        .arg(metrics_file)
        .arg("--test-settings")
        .arg(settings.path());
    cmd
}

fn run_stage1_bench(exe: &Path, existing_root: Option<PathBuf>) -> Result<(), String> {
    if !exe.exists() {
        return Err(format!("Executable not found: {}", exe.display()));
    }
    let (root, own_root) = match existing_root {
        Some(r) => {
            if !r.join(MARKER_FILE).exists() {
                return Err(format!("Missing fixture marker at {}", r.display()));
            }
            println!("Reusing disposable fixtures at {}...", r.display());
            (r, false)
        }
        None => {
            let r = default_fixture_root();
            println!(
                "Generating disposable S (1,000) and L (100,000) fixtures at {}...",
                r.display()
            );
            generate_fixtures(&r, true, false)?;
            (r, true)
        }
    };

    let res = run_stage1_inner(exe, &root);
    if own_root {
        let _ = cleanup_fixtures(&root);
    }
    res
}

fn run_stage1_inner(exe: &Path, root: &Path) -> Result<(), String> {
    let s_dir = root.join("S");
    let l_dir = root.join("L");
    let tmp_metrics = root.join("metrics_tmp.jsonl");

    // 1. S Warm Launch (1 warm-up + 30 runs)
    let _ = run_once_latency(exe, &s_dir, &tmp_metrics)?; // warm-up
    let mut s_first_paint_ms = Vec::with_capacity(30);
    let mut s_wall_ms = Vec::with_capacity(30);
    for _ in 0..30 {
        let m = run_once_latency(exe, &s_dir, &tmp_metrics)?;
        s_first_paint_ms.push(m.first_page_ms);
        s_wall_ms.push(m.wall_ms);
    }

    // 2. S Memory (10s settle + 10s median)
    let s_mem = sample_memory_window(exe, &s_dir, &tmp_metrics, 10, 10)?;

    // 3. L Latency (1 warm-up + 15 runs)
    let _ = run_once_latency(exe, &l_dir, &tmp_metrics)?; // warm-up
    let mut l_first_paint_ms = Vec::with_capacity(15);
    let mut l_final_sort_ms = Vec::with_capacity(15);
    for _ in 0..15 {
        let m = run_once_latency(exe, &l_dir, &tmp_metrics)?;
        l_first_paint_ms.push(m.first_page_ms);
        l_final_sort_ms.push(m.final_sort_ms);
    }

    // 4. L Memory (peak + 10s settle + 10s median)
    let l_mem = sample_memory_window(exe, &l_dir, &tmp_metrics, 10, 10)?;

    println!("\n=== Stage 1 Benchmark Results ===");
    print_stats("S first_page_painted (ms)", &s_first_paint_ms, 250.0);
    print_stats("S total launch->exit (ms)", &s_wall_ms, 250.0);
    println!(
        "S memory settled: PrivateWS={:.2} MiB (<=30), PrivateBytes={:.2} MiB (<=40), TotalWS={:.2} MiB, PeakWS={:.2} MiB, Handles={}, GDI={}, USER={}",
        to_mib(s_mem.settled_private_ws),
        to_mib(s_mem.settled_private_bytes),
        to_mib(s_mem.last_sample.working_set_bytes),
        to_mib(s_mem.peak_private_ws),
        s_mem.last_sample.handles,
        s_mem.last_sample.gdi,
        s_mem.last_sample.user,
    );
    print_stats("L first_page_painted (ms)", &l_first_paint_ms, 200.0);
    print_stats("L final_sorted_paint (ms)", &l_final_sort_ms, 2500.0);
    println!(
        "L memory: SettledPrivateWS={:.2} MiB (<=70), PeakPrivateBytes={:.2} MiB (<=100), SettledPrivateBytes={:.2} MiB, TotalWS={:.2} MiB, Handles={}, GDI={}, USER={}",
        to_mib(l_mem.settled_private_ws),
        to_mib(l_mem.peak_private_bytes),
        to_mib(l_mem.settled_private_bytes),
        to_mib(l_mem.last_sample.working_set_bytes),
        l_mem.last_sample.handles,
        l_mem.last_sample.gdi,
        l_mem.last_sample.user,
    );

    Ok(())
}

fn run_ten_tabs_bench(exe: &Path) -> Result<(), String> {
    if !exe.exists() {
        return Err(format!("Executable not found: {}", exe.display()));
    }
    let root = default_fixture_root();
    println!("Generating 10 S-sized fixtures at {}...", root.display());
    generate_fixtures(&root, false, true)?;
    let res = run_ten_tabs_inner(exe, &root);
    let _ = cleanup_fixtures(&root);
    res
}

fn run_ten_tabs_inner(exe: &Path, root: &Path) -> Result<(), String> {
    let metrics_file = root.join("ten_tabs.jsonl");
    let settings = TestSettings::new()?;
    let mut cmd = lc_command(exe, root.join("S"), &metrics_file, &settings);
    for idx in 2..=10 {
        cmd.arg("--bench-action")
            .arg(format!("newtab:{}", root.join(format!("S{idx}")).display()));
    }
    for idx in 0..10 {
        cmd.arg("--bench-action").arg(format!("switchtab:{idx}"));
    }
    cmd.arg("--bench-action").arg("quit");

    let t0 = Instant::now();
    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;

    let mut peak_pws = 0u64;
    let mut peak_pb = 0u64;
    let mut last = MemSample::default();
    loop {
        if let Some(s) = sample_child_memory(&child) {
            peak_pws = peak_pws.max(s.private_ws_bytes);
            peak_pb = peak_pb.max(s.private_bytes);
            last = s;
        }
        if let Ok(Some(st)) = child.try_wait() {
            if !st.success() {
                return Err(format!("10-tab run exited with {st}"));
            }
            break;
        }
        if t0.elapsed() > Duration::from_secs(20) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("10-tab run timed out".to_string());
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    println!(
        "10 S tabs: PeakPrivateWS={:.2} MiB (<=55), PeakPrivateBytes={:.2} MiB, FinalHandles={}, GDI={}, USER={}",
        to_mib(peak_pws),
        to_mib(peak_pb),
        last.handles,
        last.gdi,
        last.user
    );
    Ok(())
}

struct LatencyRun {
    wall_ms: f64,
    first_page_ms: f64,
    final_sort_ms: f64,
}

fn run_once_latency(exe: &Path, dir: &Path, metrics_file: &Path) -> Result<LatencyRun, String> {
    let _ = fs::remove_file(metrics_file);
    let settings = TestSettings::new()?;
    let t0 = Instant::now();
    let mut child = lc_command(exe, dir, metrics_file, &settings)
        .arg("--bench-exit-after-settled-ms")
        .arg("0")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to run {}: {e}", exe.display()))?;

    let status = loop {
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            break st;
        }
        if t0.elapsed() > Duration::from_secs(15) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(
                "timeout (>15s) waiting for benchmarked window to settle and exit".to_string(),
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let wall_ms = t0.elapsed().as_secs_f64() * 1000.0;
    if !status.success() {
        return Err(format!("Process exited with status: {status}"));
    }

    let raw = fs::read_to_string(metrics_file).map_err(|e| e.to_string())?;
    let mut first_us = None;
    let mut final_us = None;
    for line in raw.lines() {
        if let Ok(ev) = serde_json::from_str::<MetricLine>(line) {
            if ev.event == "first_page_painted" && first_us.is_none() {
                first_us = Some(ev.since_start_us);
            } else if ev.event == "final_sorted_paint" {
                final_us = Some(ev.since_start_us);
            }
        }
    }
    Ok(LatencyRun {
        wall_ms,
        first_page_ms: first_us.unwrap_or(0) as f64 / 1000.0,
        final_sort_ms: final_us.unwrap_or(0) as f64 / 1000.0,
    })
}

struct MemWindow {
    settled_private_ws: u64,
    settled_private_bytes: u64,
    peak_private_ws: u64,
    peak_private_bytes: u64,
    last_sample: MemSample,
}

fn sample_memory_window(
    exe: &Path,
    dir: &Path,
    metrics_file: &Path,
    wait_after_settled_secs: u64,
    measure_secs: u64,
) -> Result<MemWindow, String> {
    let _ = fs::remove_file(metrics_file);
    let total_exit_ms = (wait_after_settled_secs + measure_secs + 1) * 1000;
    let settings = TestSettings::new()?;
    let mut child = lc_command(exe, dir, metrics_file, &settings)
        .arg("--bench-exit-after-settled-ms")
        .arg(total_exit_ms.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to spawn {}: {e}", exe.display()))?;

    let mut peak_pws = 0u64;
    let mut peak_pb = 0u64;
    let mut last = MemSample::default();
    let mut settled_at: Option<Instant> = None;
    let mut settled_samples = Vec::new();
    let start = Instant::now();

    loop {
        if let Some(s) = sample_child_memory(&child) {
            peak_pws = peak_pws.max(s.private_ws_bytes);
            peak_pb = peak_pb.max(s.private_bytes);
            last = s;

            if settled_at.is_none() && has_final_sorted_paint(metrics_file) {
                settled_at = Some(Instant::now());
            }
            if let Some(sa) = settled_at {
                let elapsed = sa.elapsed();
                if elapsed >= Duration::from_secs(wait_after_settled_secs) {
                    settled_samples.push(s);
                    if elapsed >= Duration::from_secs(wait_after_settled_secs + measure_secs) {
                        break;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                }
            }
        }
        if start.elapsed() > Duration::from_secs(wait_after_settled_secs + measure_secs + 15) {
            break;
        }
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    let _ = child.wait();
    let mut pws_list: Vec<u64> = settled_samples.iter().map(|s| s.private_ws_bytes).collect();
    let mut pb_list: Vec<u64> = settled_samples.iter().map(|s| s.private_bytes).collect();
    pws_list.sort_unstable();
    pb_list.sort_unstable();
    let settled_pws = pws_list
        .get(pws_list.len() / 2)
        .copied()
        .unwrap_or(last.private_ws_bytes);
    let settled_pb = pb_list
        .get(pb_list.len() / 2)
        .copied()
        .unwrap_or(last.private_bytes);

    Ok(MemWindow {
        settled_private_ws: settled_pws,
        settled_private_bytes: settled_pb,
        peak_private_ws: peak_pws,
        peak_private_bytes: peak_pb,
        last_sample: last,
    })
}

fn has_final_sorted_paint(metrics_file: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(metrics_file) else {
        return false;
    };
    raw.lines().any(|l| l.contains("\"final_sorted_paint\""))
}

fn sample_child_memory(child: &Child) -> Option<MemSample> {
    let raw_h = child.as_raw_handle();
    let h = HANDLE(raw_h);
    let mut pmc = PROCESS_MEMORY_COUNTERS_EX2 {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        GetProcessMemoryInfo(
            h,
            &mut pmc as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
            pmc.cb,
        )
    };
    if ok.is_err() {
        return None;
    }
    let mut handles = 0u32;
    let _ = unsafe { GetProcessHandleCount(h, &mut handles) };
    let gdi = unsafe { GetGuiResources(h, GR_GDIOBJECTS) };
    let user = unsafe { GetGuiResources(h, GR_USEROBJECTS) };

    Some(MemSample {
        private_ws_bytes: pmc.PrivateWorkingSetSize as u64,
        private_bytes: pmc.PrivateUsage as u64,
        working_set_bytes: pmc.WorkingSetSize as u64,
        handles,
        gdi,
        user,
    })
}

fn print_stats(label: &str, values: &[f64], target: f64) {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n = sorted.len();
    let median = if n == 0 { 0.0 } else { sorted[n / 2] };
    let p95_idx = if n == 0 {
        0
    } else {
        ((0.95 * n as f64).ceil() as usize)
            .saturating_sub(1)
            .min(n - 1)
    };
    let p95 = sorted.get(p95_idx).copied().unwrap_or(0.0);
    let worst = sorted.last().copied().unwrap_or(0.0);
    let pass = if p95 <= target { "PASS" } else { "MISS" };
    println!(
        "{label}: n={n} median={median:.2} p95={p95:.2} worst={worst:.2} (target <={target:.0}) [{pass}]"
    );
}

fn to_mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn default_fixture_root() -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    std::env::temp_dir().join(format!("lc-fixtures-{}-{}", std::process::id(), ts))
}

fn generate_fixtures(root: &Path, include_l: bool, include_s_multi: bool) -> Result<(), String> {
    if root.exists() {
        return Err(format!("Refusing existing destination: {}", root.display()));
    }
    let temp = fs::canonicalize(std::env::temp_dir()).map_err(|e| e.to_string())?;
    let parent = root.parent().ok_or("Missing parent dir")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let canon_parent = fs::canonicalize(parent).map_err(|e| e.to_string())?;
    if !canon_parent.starts_with(&temp) {
        return Err(format!(
            "Refusing fixture root outside temp dir: {}",
            canon_parent.display()
        ));
    }

    fs::create_dir(root).map_err(|e| e.to_string())?;
    let mut created_fixtures = Vec::new();

    let s_dir = root.join("S");
    create_numbered_fixture(&s_dir, "s", 100, 900, 128)?;
    created_fixtures.push("S".to_string());

    if include_s_multi {
        for idx in 2..=10 {
            let name = format!("S{idx}");
            create_numbered_fixture(&root.join(&name), &format!("t{idx}_"), 100, 900, 128)?;
            created_fixtures.push(name);
        }
    }

    let empty_dir = root.join("Empty");
    fs::create_dir_all(&empty_dir).map_err(|e| e.to_string())?;
    created_fixtures.push("Empty".to_string());

    let edge_dir = root.join("Edge");
    create_edge_fixture(&edge_dir)?;
    created_fixtures.push("Edge".to_string());

    if include_l {
        let l_dir = root.join("L");
        create_numbered_fixture(&l_dir, "large_", 1_000, 99_000, 0)?;
        created_fixtures.push("L".to_string());
    }

    let marker = FixtureMarker {
        app: "LightCommander-TestFixture".to_string(),
        created_unix: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        root: root.display().to_string(),
        fixtures: created_fixtures,
    };
    let json = serde_json::to_string_pretty(&marker).map_err(|e| e.to_string())?;
    fs::write(root.join(MARKER_FILE), json).map_err(|e| e.to_string())?;
    Ok(())
}

fn create_numbered_fixture(
    dir: &Path,
    prefix: &str,
    folders: usize,
    files: usize,
    file_bytes: usize,
) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let exts = [
        "txt", "md", "json", "csv", "log", "rs", "png", "bin", "xml", "toml",
    ];
    let payload = vec![b'L'; file_bytes];
    let base_ft: u64 = 134_116_704_000_000_000;

    for i in 0..folders {
        let uni = if i % 25 == 0 { "_αβ" } else { "" };
        let name = format!("{prefix}folder_{i}{uni}_workspace_dir");
        let p = dir.join(name);
        fs::create_dir(&p).map_err(|e| e.to_string())?;
        if i % 10 == 0 {
            let _ = set_item_mtime(&p, base_ft + (i as u64) * 600_000_000, true);
        }
    }

    for i in 0..files {
        let ext = exts[i % exts.len()];
        let uni = if i % 50 == 0 { "_éñ" } else { "" };
        let num = (i * 7) % 10000;
        let name = format!("{prefix}item_{num}_{i}{uni}_sample.{ext}");
        let p = dir.join(name);
        let mut f = fs::File::create(&p).map_err(|e| e.to_string())?;
        if !payload.is_empty() {
            f.write_all(&payload).map_err(|e| e.to_string())?;
        }
        drop(f);
        if i % 20 == 0 {
            let _ = set_item_mtime(&p, base_ft + (i as u64) * 100_000_000, false);
        }
    }
    Ok(())
}

fn create_edge_fixture(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let names = [
        ".gitignore",
        "file with spaces.txt",
        "café_résumé_naïve.md",
        "emoji_🚀_folder_test.txt",
        "combining_e\u{0301}_mark.txt",
        "rtl_\u{202E}txt.doc",
        "prefix_1.txt",
        "prefix_2.txt",
        "prefix_10.txt",
        "alpha & beta.txt",
    ];
    for n in names {
        let _ = fs::write(dir.join(n), b"edge");
    }
    let hidden = dir.join(".hidden_item.txt");
    let _ = fs::write(&hidden, b"hidden");
    set_attrs(&hidden, FILE_ATTRIBUTE_HIDDEN.0);

    let prot = dir.join("protected_os.sys");
    let _ = fs::write(&prot, b"sys");
    set_attrs(&prot, FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0);

    let mut deep = dir.to_path_buf();
    for seg in 0..6 {
        deep = deep.join(format!(
            "deep_segment_{seg}_0123456789abcdefghijklmnopqrstuvwxyz"
        ));
        let ext = to_extended_path(&deep);
        fs::create_dir_all(&ext).map_err(|e| e.to_string())?;
    }
    let deep_file = to_extended_path(&deep.join("deep_leaf_file_beyond_max_path.txt"));
    fs::write(&deep_file, b"deep").map_err(|e| e.to_string())?;

    Ok(())
}

fn to_extended_path(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if s.starts_with(r"\\?\") {
        p.to_path_buf()
    } else if let Some(rest) = s.strip_prefix(r"\\") {
        PathBuf::from(format!(r"\\?\UNC\{rest}"))
    } else {
        PathBuf::from(format!(r"\\?\{s}"))
    }
}

fn set_attrs(path: &Path, attrs: u32) {
    let h = HSTRING::from(path.as_os_str());
    unsafe {
        let _ = SetFileAttributesW(
            &h,
            windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(attrs),
        );
    }
}

fn set_item_mtime(path: &Path, ft_ticks: u64, is_dir: bool) -> Result<(), String> {
    let hstr = HSTRING::from(path.as_os_str());
    let flags = if is_dir {
        FILE_FLAG_BACKUP_SEMANTICS
    } else {
        windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0)
    };
    unsafe {
        let h: HANDLE = CreateFileW(
            &hstr,
            FILE_WRITE_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            flags,
            None,
        )
        .map_err(|e| e.to_string())?;
        let ft = FILETIME {
            dwLowDateTime: (ft_ticks & 0xFFFF_FFFF) as u32,
            dwHighDateTime: (ft_ticks >> 32) as u32,
        };
        let res = SetFileTime(h, None, None, Some(&ft));
        let _ = CloseHandle(h);
        res.map_err(|e| e.to_string())
    }
}

fn cleanup_fixtures(root: &Path) -> Result<(), String> {
    let marker_path = root.join(MARKER_FILE);
    if !marker_path.exists() {
        return Err("Refusing cleanup: missing fixture marker".to_string());
    }
    let data = fs::read_to_string(&marker_path).map_err(|e| e.to_string())?;
    let marker: FixtureMarker = serde_json::from_str(&data).map_err(|e| e.to_string())?;
    if marker.app != "LightCommander-TestFixture" {
        return Err("Refusing cleanup: invalid marker app".to_string());
    }
    let temp = fs::canonicalize(std::env::temp_dir()).map_err(|e| e.to_string())?;
    let canon_root = fs::canonicalize(root).map_err(|e| e.to_string())?;
    if !canon_root.starts_with(&temp) || canon_root == temp {
        return Err("Refusing cleanup: root is not safely inside temp dir".to_string());
    }
    remove_tree_safe(&canon_root, &canon_root)
}

fn remove_tree_safe(root: &Path, current: &Path) -> Result<(), String> {
    for entry in fs::read_dir(to_extended_path(current)).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        let p = entry.path();
        if ft.is_symlink() {
            fs::remove_file(&p)
                .or_else(|_| fs::remove_dir(&p))
                .map_err(|e| e.to_string())?;
            continue;
        }
        let canon = fs::canonicalize(&p).map_err(|e| e.to_string())?;
        if !canon.starts_with(root) {
            return Err(format!(
                "Refusing to traverse outside fixture root: {}",
                canon.display()
            ));
        }
        if ft.is_dir() {
            remove_tree_safe(root, &p)?;
        } else {
            set_attrs(&p, 0x80);
            fs::remove_file(&p).map_err(|e| e.to_string())?;
        }
    }
    set_attrs(current, 0x10);
    fs::remove_dir(to_extended_path(current)).map_err(|e| e.to_string())
}

#[derive(Serialize)]
struct StatsSummary {
    label: String,
    n: usize,
    median: f64,
    p95: f64,
    worst: f64,
    target: f64,
    pass: bool,
}

#[derive(Serialize)]
struct ChurnSnapshot {
    run: usize,
    cycle: usize,
    private_bytes: u64,
    private_ws: u64,
    handles: u32,
    gdi: u32,
    user: u32,
}

#[derive(Serialize)]
struct FullBenchReport {
    exe: String,
    binary_metadata: BinaryMetadata,
    machine: MachineInfo,
    latencies: Vec<StatsSummary>,
    s_settled_private_ws_mib: f64,
    s_settled_private_bytes_mib: f64,
    l_settled_private_ws_mib: f64,
    l_peak_private_bytes_mib: f64,
    ten_tabs_settled_private_ws_mib: f64,
    ten_tabs_peak_private_ws_mib: f64,
    ten_tabs_peak_private_bytes_mib: f64,
    idle_cpu_pct_of_one_core: f64,
    churn_pb_growth_mib: Vec<f64>,
    churn_handle_growth: Vec<i64>,
    churn_gdi_growth: Vec<i64>,
    churn_user_growth: Vec<i64>,
    churn_exit_ms: Vec<f64>,
    churn_trace: Vec<ChurnSnapshot>,
}

fn summarize(label: &str, values: &[f64], target: f64) -> StatsSummary {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n = sorted.len();
    let median = if n == 0 { 0.0 } else { sorted[n / 2] };
    let p95_idx = if n == 0 {
        0
    } else {
        ((0.95 * n as f64).ceil() as usize)
            .saturating_sub(1)
            .min(n - 1)
    };
    let p95 = sorted.get(p95_idx).copied().unwrap_or(0.0);
    let worst = sorted.last().copied().unwrap_or(0.0);
    let pass = n > 0 && p95 <= target;
    println!(
        "{label}: n={n} median={median:.2} p95={p95:.2} worst={worst:.2} (target <={target:.0}) [{}]",
        if pass { "PASS" } else { "MISS" }
    );
    StatsSummary {
        label: label.to_string(),
        n,
        median,
        p95,
        worst,
        target,
        pass,
    }
}

fn ensure_s_multi_in_root(root: &Path) -> Result<(), String> {
    if !root.join(MARKER_FILE).exists() {
        return Err(format!("Missing fixture marker at {}", root.display()));
    }
    for idx in 2..=10 {
        let dir = root.join(format!("S{idx}"));
        if !dir.exists() {
            create_numbered_fixture(&dir, &format!("t{idx}_"), 100, 900, 128)?;
        }
    }
    Ok(())
}

fn parse_metrics_file(path: &Path) -> Result<Vec<MetricLine>, String> {
    let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for line in raw.lines() {
        if let Ok(m) = serde_json::from_str::<MetricLine>(line) {
            out.push(m);
        }
    }
    Ok(out)
}

fn run_s_in_window_nav(exe: &Path, root: &Path) -> Result<Vec<f64>, String> {
    let mfile = root.join("s_inwin_metrics.jsonl");
    let _ = fs::remove_file(&mfile);
    let s1 = root.join("S").display().to_string();
    let s2 = root.join("S2").display().to_string();

    let settings = TestSettings::new()?;
    let mut cmd = lc_command(exe, &s1, &mfile, &settings);
    cmd.arg("--bench-action").arg("wait_settled");
    for i in 0..30 {
        let target = if i % 2 == 0 { &s2 } else { &s1 };
        cmd.arg("--bench-action")
            .arg(format!("nav:{target}"))
            .arg("--bench-action")
            .arg("wait_settled");
    }
    cmd.arg("--bench-action").arg("quit");

    let t0 = Instant::now();
    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let status = loop {
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            break st;
        }
        if t0.elapsed() > Duration::from_secs(30) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("s_in_window_nav timed out".to_string());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if !status.success() {
        return Err(format!("s_in_window_nav exited {status}"));
    }

    let events = parse_metrics_file(&mfile)?;
    let _ = fs::remove_file(&mfile);
    let mut nav_starts: HashMap<(u64, u64), u64> = HashMap::new();
    let mut deltas = Vec::new();
    for ev in &events {
        if let (Some(tid), Some(gen_id)) = (ev.tab_id, ev.nav_gen) {
            if ev.event == "nav_start" && gen_id >= 2 {
                nav_starts.insert((tid, gen_id), ev.since_start_us);
            } else if ev.event == "first_page_painted"
                && gen_id >= 2
                && let Some(st) = nav_starts.get(&(tid, gen_id))
            {
                deltas.push(ev.since_start_us.saturating_sub(*st) as f64 / 1000.0);
            }
        }
    }
    Ok(deltas)
}

fn run_l_filter_bench(exe: &Path, root: &Path) -> Result<Vec<f64>, String> {
    let mfile = root.join("l_filter_metrics.jsonl");
    let _ = fs::remove_file(&mfile);
    let l_dir = root.join("L");
    let settings = TestSettings::new()?;
    let mut cmd = lc_command(exe, &l_dir, &mfile, &settings);
    cmd.arg("--bench-action").arg("wait_settled");
    for i in 0..16 {
        let q = match i % 3 {
            0 => "99",
            1 => "42",
            _ => "",
        };
        cmd.arg("--bench-action")
            .arg(format!("filter:{q}"))
            .arg("--bench-action")
            .arg("wait_settled");
    }
    cmd.arg("--bench-action").arg("quit");

    let t0 = Instant::now();
    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let status = loop {
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            break st;
        }
        if t0.elapsed() > Duration::from_secs(30) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("l_filter_bench timed out".to_string());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if !status.success() {
        return Err(format!("l_filter_bench exited {status}"));
    }

    let events = parse_metrics_file(&mfile)?;
    let _ = fs::remove_file(&mfile);
    let mut last_filter_start: Option<u64> = None;
    let mut deltas = Vec::new();
    for ev in &events {
        if ev.event == "filter_start" {
            last_filter_start = Some(ev.since_start_us);
        } else if ev.event == "final_sorted_paint"
            && let Some(fs_us) = last_filter_start.take()
        {
            deltas.push(ev.since_start_us.saturating_sub(fs_us) as f64 / 1000.0);
        }
    }
    Ok(deltas)
}

unsafe extern "system" fn find_pid_hwnd_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let pair = unsafe { &mut *(lparam.0 as *mut (u32, isize)) };
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == pair.0 && unsafe { IsWindowVisible(hwnd).as_bool() } {
        pair.1 = hwnd.0 as isize;
        return BOOL(0);
    }
    BOOL(1)
}

fn find_visible_hwnd_for_pid(pid: u32) -> Option<HWND> {
    let mut data = (pid, 0isize);
    unsafe {
        let _ = EnumWindows(Some(find_pid_hwnd_cb), LPARAM(&mut data as *mut _ as isize));
    }
    if data.1 != 0 {
        Some(HWND(data.1 as *mut _))
    } else {
        None
    }
}

fn run_l_responsiveness_probe(exe: &Path, root: &Path) -> Result<Vec<f64>, String> {
    let mfile = root.join("l_resp_metrics.jsonl");
    let _ = fs::remove_file(&mfile);
    let l_dir = root.join("L");
    let settings = TestSettings::new()?;
    let mut child = lc_command(exe, &l_dir, &mfile, &settings)
        .arg("--bench-action")
        .arg("wait_settled")
        .arg("--bench-action")
        .arg("filter:99")
        .arg("--bench-action")
        .arg("wait_settled")
        .arg("--bench-action")
        .arg("filter:")
        .arg("--bench-action")
        .arg("wait_settled")
        .arg("--bench-action")
        .arg("quit")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;

    let pid = child.id();
    let mut samples_ms = Vec::new();
    let t0 = Instant::now();
    loop {
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            break;
        }
        if let Some(hwnd) = find_visible_hwnd_for_pid(pid) {
            let p0 = Instant::now();
            let mut result_ptr = 0usize;
            let ok = unsafe {
                SendMessageTimeoutW(
                    hwnd,
                    WM_NULL,
                    WPARAM(0),
                    LPARAM(0),
                    SMTO_ABORTIFHUNG | SMTO_BLOCK,
                    5000,
                    Some(&mut result_ptr),
                )
            };
            if ok.0 != 0 {
                samples_ms.push(p0.elapsed().as_secs_f64() * 1000.0);
            }
        }
        if t0.elapsed() > Duration::from_secs(20) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("l_responsiveness_probe timed out".to_string());
        }
        std::thread::sleep(Duration::from_millis(12));
    }
    let _ = fs::remove_file(&mfile);
    Ok(samples_ms)
}

fn run_slow_escape_bench(exe: &Path, root: &Path) -> Result<(Vec<f64>, Vec<f64>), String> {
    let mfile = root.join("slow_escape_metrics.jsonl");
    let s_dir = root.join("S").display().to_string();
    let mut parallel_s_ms = Vec::new();
    let mut cancel_ack_ms = Vec::new();

    for _ in 0..10 {
        let _ = fs::remove_file(&mfile);
        let settings = TestSettings::new()?;
        let mut child = lc_command(exe, r"C:\lc-fake-slow-path", &mfile, &settings)
            .arg("--test-fake-dir")
            .arg("slow:15000")
            .arg("--bench-action")
            .arg(format!("newtab:{s_dir}"))
            .arg("--bench-action")
            .arg("wait_settled")
            .arg("--bench-action")
            .arg("switchtab:0")
            .arg("--bench-action")
            .arg("cancel")
            .arg("--bench-action")
            .arg("quit")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;

        let pid = child.id();
        let t0 = Instant::now();
        // Wait for window & measure WM_NULL responsiveness on stalled tab while actions run
        let mut ping_before_cancel = None;
        loop {
            if let Ok(Some(st)) = child.try_wait() {
                if !st.success() {
                    return Err(format!("slow_escape exited {st}"));
                }
                break;
            }
            if ping_before_cancel.is_none()
                && let Some(hwnd) = find_visible_hwnd_for_pid(pid)
            {
                let p0 = Instant::now();
                let mut res = 0usize;
                let ok = unsafe {
                    SendMessageTimeoutW(
                        hwnd,
                        WM_NULL,
                        WPARAM(0),
                        LPARAM(0),
                        SMTO_ABORTIFHUNG | SMTO_BLOCK,
                        2000,
                        Some(&mut res),
                    )
                };
                if ok.0 != 0 {
                    ping_before_cancel = Some(p0.elapsed().as_secs_f64() * 1000.0);
                }
            }
            if t0.elapsed() > Duration::from_secs(10) {
                let _ = child.kill();
                let _ = child.wait();
                return Err("slow_escape timed out (>10s)".to_string());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let events = parse_metrics_file(&mfile)?;
        let tab2_start = events
            .iter()
            .find(|e| e.event == "nav_start" && e.tab_id == Some(2))
            .map(|e| e.since_start_us);
        let tab2_paint = events
            .iter()
            .find(|e| e.event == "first_page_painted" && e.tab_id == Some(2))
            .map(|e| e.since_start_us);
        if let (Some(s), Some(p)) = (tab2_start, tab2_paint) {
            parallel_s_ms.push(p.saturating_sub(s) as f64 / 1000.0);
        }
        let cancel_ev = events
            .iter()
            .find(|e| e.event == "cancel_ack")
            .map(|e| e.since_start_us);
        if let (Some(p), Some(c)) = (tab2_paint, cancel_ev) {
            // cancel runs right after wait_settled + switchtab:0; also record ping responsiveness
            let _ = (p, c);
        }
        if let Some(ping) = ping_before_cancel {
            cancel_ack_ms.push(ping);
        }
    }
    let _ = fs::remove_file(&mfile);
    Ok((cancel_ack_ms, parallel_s_ms))
}

fn sample_ten_tabs_settled(exe: &Path, root: &Path) -> Result<(f64, f64, f64), String> {
    let mfile = root.join("ten_tabs_settled.jsonl");
    let _ = fs::remove_file(&mfile);
    let settings = TestSettings::new()?;
    let mut cmd = lc_command(exe, root.join("S"), &mfile, &settings);
    for idx in 2..=10 {
        cmd.arg("--bench-action")
            .arg(format!("newtab:{}", root.join(format!("S{idx}")).display()))
            .arg("--bench-action")
            .arg("wait_settled");
    }
    cmd.arg("--bench-exit-after-settled-ms").arg("12000");

    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;

    let mut peak_pws = 0u64;
    let mut peak_pb = 0u64;
    let mut settled_pws_samples = Vec::new();
    let start = Instant::now();
    let mut all_opened_at: Option<Instant> = None;

    loop {
        if let Some(s) = sample_child_memory(&child) {
            peak_pws = peak_pws.max(s.private_ws_bytes);
            peak_pb = peak_pb.max(s.private_bytes);
            if all_opened_at.is_none()
                && let Ok(events) = parse_metrics_file(&mfile)
                && events
                    .iter()
                    .any(|e| e.event == "first_page_painted" && e.tab_id == Some(10))
            {
                all_opened_at = Some(Instant::now());
            }
            if let Some(oa) = all_opened_at
                && oa.elapsed() >= Duration::from_secs(5)
            {
                settled_pws_samples.push(s.private_ws_bytes);
            }
        }
        if let Ok(Some(st)) = child.try_wait() {
            if !st.success() {
                return Err(format!("ten_tabs_settled exited {st}"));
            }
            break;
        }
        if start.elapsed() > Duration::from_secs(30) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("ten_tabs_settled timed out".to_string());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = fs::remove_file(&mfile);
    settled_pws_samples.sort_unstable();
    let settled_pws = settled_pws_samples
        .get(settled_pws_samples.len() / 2)
        .copied()
        .unwrap_or(peak_pws);
    Ok((to_mib(settled_pws), to_mib(peak_pws), to_mib(peak_pb)))
}

fn filetime_to_100ns(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn read_child_cpu_100ns(child: &Child) -> Option<u64> {
    let h = HANDLE(child.as_raw_handle());
    let mut create = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    if unsafe { GetProcessTimes(h, &mut create, &mut exit, &mut kernel, &mut user) }.is_ok() {
        Some(filetime_to_100ns(kernel) + filetime_to_100ns(user))
    } else {
        None
    }
}

fn measure_idle_cpu_60s(exe: &Path, root: &Path) -> Result<f64, String> {
    let mfile = root.join("idle_cpu_metrics.jsonl");
    let _ = fs::remove_file(&mfile);
    println!("Measuring 60 s idle CPU on settled S window...");
    let settings = TestSettings::new()?;
    let mut child = lc_command(exe, root.join("S"), &mfile, &settings)
        .arg("--bench-exit-after-settled-ms")
        .arg("65000")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;

    let t0 = Instant::now();
    while !has_final_sorted_paint(&mfile) {
        if let Ok(Some(st)) = child.try_wait() {
            return Err(format!("idle window exited early: {st}"));
        }
        if t0.elapsed() > Duration::from_secs(10) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("idle window never settled".to_string());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_secs(3));
    let cpu0 = read_child_cpu_100ns(&child).ok_or("GetProcessTimes t0 failed")?;
    let wall0 = Instant::now();
    std::thread::sleep(Duration::from_secs(60));
    let wall_secs = wall0.elapsed().as_secs_f64();
    let cpu1 = read_child_cpu_100ns(&child).ok_or("GetProcessTimes t1 failed")?;
    let _ = child.wait();
    let _ = fs::remove_file(&mfile);

    let cpu_secs = (cpu1.saturating_sub(cpu0) as f64) * 1e-7;
    let pct_of_one_core = (cpu_secs / wall_secs) * 100.0;
    println!(
        "60s idle CPU: cpu_secs={cpu_secs:.4}s over {wall_secs:.2}s => {pct_of_one_core:.4}% of 1 core (target <=0.10%)"
    );
    Ok(pct_of_one_core)
}

fn run_l_in_window_nav(exe: &Path, root: &Path) -> Result<Vec<f64>, String> {
    let mfile = root.join("l_inwin_metrics.jsonl");
    let _ = fs::remove_file(&mfile);
    let s_dir = root.join("S").display().to_string();
    let l_dir = root.join("L").display().to_string();

    let settings = TestSettings::new()?;
    let mut cmd = lc_command(exe, &s_dir, &mfile, &settings);
    cmd.arg("--bench-action").arg("wait_settled");
    for _ in 0..15 {
        cmd.arg("--bench-action")
            .arg(format!("nav:{l_dir}"))
            .arg("--bench-action")
            .arg("wait_settled")
            .arg("--bench-action")
            .arg(format!("nav:{s_dir}"))
            .arg("--bench-action")
            .arg("wait_settled");
    }
    cmd.arg("--bench-action").arg("quit");

    let t0 = Instant::now();
    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let status = loop {
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            break st;
        }
        if t0.elapsed() > Duration::from_secs(60) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("l_in_window_nav timed out".to_string());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if !status.success() {
        return Err(format!("l_in_window_nav exited {status}"));
    }
    let events = parse_metrics_file(&mfile)?;
    let _ = fs::remove_file(&mfile);
    let mut nav_starts: HashMap<(u64, u64), u64> = HashMap::new();
    let mut deltas = Vec::new();
    for ev in &events {
        if let (Some(tid), Some(gen_id)) = (ev.tab_id, ev.nav_gen) {
            // Even nav_gen >= 2 are nav:L (odd nav_gen >= 3 are nav:S)
            if gen_id >= 2 && gen_id % 2 == 0 {
                if ev.event == "nav_start" {
                    nav_starts.insert((tid, gen_id), ev.since_start_us);
                } else if ev.event == "first_page_painted"
                    && let Some(st) = nav_starts.get(&(tid, gen_id))
                {
                    deltas.push(ev.since_start_us.saturating_sub(*st) as f64 / 1000.0);
                }
            }
        }
    }
    Ok(deltas)
}

fn run_churn_suite(
    exe: &Path,
    root: &Path,
    run_id: usize,
    trace: &mut Vec<ChurnSnapshot>,
) -> Result<(f64, i64, i64, i64, f64), String> {
    let mfile = root.join(format!("churn_{run_id}.jsonl"));
    let afile = root.join(format!("churn_{run_id}.actions"));
    let _ = fs::remove_file(&mfile);
    let _ = fs::remove_file(&afile);
    let s1 = root.join("S").display().to_string();
    let s2 = root.join("S2").display().to_string();
    let l_dir = root.join("L").display().to_string();

    let mut actions = String::from("wait_settled\n");
    // 100 cycles alternating L, cancel, S, newtab/closetab, and filter typing
    for c in 0..100 {
        if c % 5 == 0 {
            actions.push_str(&format!(
                "nav:{l_dir}\nwait_settled\nfilter:99\nwait_settled\nfilter:\n"
            ));
        } else {
            actions.push_str(&format!("nav:{l_dir}\ncancel\n"));
        }
        actions.push_str(&format!(
            "nav:{s1}\nwait_settled\nnewtab:{s2}\nwait_settled\nclosetab\n"
        ));
        if c == 9 {
            actions.push_str(&format!("nav:{s1}\nwait_settled\n"));
            for _ in 0..25 {
                actions.push_str("noop\n");
            }
            actions.push_str("mark:churn_base\n");
        }
    }
    actions.push_str(&format!("nav:{s1}\nwait_settled\n"));
    for _ in 0..25 {
        actions.push_str("noop\n");
    }
    actions.push_str("mark:churn_end\n");
    for _ in 0..5 {
        actions.push_str("noop\n");
    }
    actions.push_str("quit\n");
    fs::write(&afile, actions).map_err(|e| e.to_string())?;

    let settings = TestSettings::new()?;
    let mut cmd = lc_command(exe, &s1, &mfile, &settings);
    cmd.arg("--bench-actions-file").arg(&afile);

    let t0 = Instant::now();
    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;

    let mut samples = Vec::new();
    let mut base_sample: Option<MemSample> = None;
    let mut end_sample: Option<MemSample> = None;
    loop {
        if let Some(s) = sample_child_memory(&child)
            && s.handles >= 100
        {
            samples.push(s);
            if let Ok(events) = parse_metrics_file(&mfile) {
                if base_sample.is_none()
                    && events.iter().any(|e| {
                        e.event == "bench_mark" && e.detail.as_deref() == Some("churn_base")
                    })
                {
                    base_sample = Some(s);
                }
                if end_sample.is_none()
                    && events.iter().any(|e| {
                        e.event == "bench_mark" && e.detail.as_deref() == Some("churn_end")
                    })
                {
                    end_sample = Some(s);
                }
            }
        }
        if let Ok(Some(st)) = child.try_wait() {
            if !st.success() {
                return Err(format!("churn run {run_id} exited {st}"));
            }
            break;
        }
        if t0.elapsed() > Duration::from_secs(180) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("churn run {run_id} timed out"));
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    let exit_ms = parse_metrics_file(&mfile)
        .ok()
        .and_then(|evs| {
            let qs = evs
                .iter()
                .find(|e| e.event == "bench_quit_start")
                .map(|e| e.since_start_us);
            let er = evs
                .iter()
                .find(|e| e.event == "exit_ready")
                .map(|e| e.since_start_us);
            match (qs, er) {
                (Some(a), Some(b)) => Some(b.saturating_sub(a) as f64 / 1000.0),
                _ => None,
            }
        })
        .unwrap_or(0.0);
    let _ = fs::remove_file(&mfile);
    let _ = fs::remove_file(&afile);

    let base_idx = (samples.len() / 10).min(samples.len().saturating_sub(1));
    let base = base_sample.unwrap_or_else(|| samples.get(base_idx).copied().unwrap_or_default());
    let last = end_sample.unwrap_or_else(|| samples.last().copied().unwrap_or(base));
    for (step_idx, s) in samples.iter().enumerate() {
        if step_idx == base_idx || step_idx + 1 == samples.len() || step_idx % 25 == 0 {
            trace.push(ChurnSnapshot {
                run: run_id,
                cycle: step_idx,
                private_bytes: s.private_bytes,
                private_ws: s.private_ws_bytes,
                handles: s.handles,
                gdi: s.gdi,
                user: s.user,
            });
        }
    }
    let pb_delta_mib = (last.private_bytes as f64 - base.private_bytes as f64) / (1024.0 * 1024.0);
    let handle_delta = last.handles as i64 - base.handles as i64;
    let gdi_delta = last.gdi as i64 - base.gdi as i64;
    let user_delta = last.user as i64 - base.user as i64;
    println!(
        "Churn run #{run_id} (settled S base -> end): PrivateBytes delta={pb_delta_mib:+.2} MiB (<=5), Handles={handle_delta:+} (<=10), GDI={gdi_delta:+} (<=3), USER={user_delta:+} (<=3), clean_exit={exit_ms:.1} ms (<=2000)"
    );
    Ok((pb_delta_mib, handle_delta, gdi_delta, user_delta, exit_ms))
}

fn run_full_bench(
    exe: &Path,
    existing_root: Option<PathBuf>,
    out_dir: &Path,
) -> Result<(), String> {
    if !exe.exists() {
        return Err(format!("Executable not found: {}", exe.display()));
    }
    fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let (root, own_root) = match existing_root {
        Some(r) => {
            ensure_s_multi_in_root(&r)?;
            println!("Reusing fixtures at {} (ensured S2..S10)...", r.display());
            (r, false)
        }
        None => {
            let r = default_fixture_root();
            println!("Generating full fixtures at {}...", r.display());
            generate_fixtures(&r, true, true)?;
            (r, true)
        }
    };

    let res = run_full_bench_inner(exe, &root, out_dir);
    if own_root {
        let _ = cleanup_fixtures(&root);
    }
    res
}

fn run_full_bench_inner(exe: &Path, root: &Path, out_dir: &Path) -> Result<(), String> {
    let s_dir = root.join("S");
    let l_dir = root.join("L");
    let tmp_metrics = root.join("full_bench_tmp.jsonl");

    // 1. S Warm Launch (1 warm-up + 30 runs)
    let _ = run_once_latency(exe, &s_dir, &tmp_metrics)?;
    let mut s_launch_fp = Vec::with_capacity(30);
    for _ in 0..30 {
        s_launch_fp.push(run_once_latency(exe, &s_dir, &tmp_metrics)?.first_page_ms);
    }

    // 2. S In-window Navigation (30 runs)
    let s_inwin_fp = run_s_in_window_nav(exe, root)?;

    // 3. L Latency (1 warm-up + 15 runs launch + 15 runs in-window)
    let _ = run_once_latency(exe, &l_dir, &tmp_metrics)?;
    let mut l_fp = Vec::with_capacity(15);
    let mut l_sort = Vec::with_capacity(15);
    for _ in 0..15 {
        let m = run_once_latency(exe, &l_dir, &tmp_metrics)?;
        l_fp.push(m.first_page_ms);
        l_sort.push(m.final_sort_ms);
    }
    let l_inwin_fp = run_l_in_window_nav(exe, root)?;

    // 4. L Local Filter (15+)
    let l_filter = run_l_filter_bench(exe, root)?;

    // 5. Responsiveness probe during L load/sort/filter
    let l_resp = run_l_responsiveness_probe(exe, root)?;

    // 6. Slow path escape (10 runs)
    let (slow_ping_ms, slow_parallel_s_ms) = run_slow_escape_bench(exe, root)?;

    // 7. Memory windows
    let s_mem = sample_memory_window(exe, &s_dir, &tmp_metrics, 10, 10)?;
    let l_mem = sample_memory_window(exe, &l_dir, &tmp_metrics, 10, 10)?;
    let (ten_settled_pws, ten_peak_pws, ten_peak_pb) = sample_ten_tabs_settled(exe, root)?;
    let _ = fs::remove_file(&tmp_metrics);

    // 8. 60 s Idle CPU
    let idle_cpu = measure_idle_cpu_60s(exe, root)?;

    // 9. 2x 100-cycle Churn
    let mut churn_trace = Vec::new();
    let mut churn_pb = Vec::new();
    let mut churn_h = Vec::new();
    let mut churn_gdi = Vec::new();
    let mut churn_user = Vec::new();
    let mut churn_exit = Vec::new();
    for r in 1..=2 {
        let (pb, h, g, u, ex) = run_churn_suite(exe, root, r, &mut churn_trace)?;
        churn_pb.push(pb);
        churn_h.push(h);
        churn_gdi.push(g);
        churn_user.push(u);
        churn_exit.push(ex);
    }

    println!("\n=== Full Section 6 Summary ===");
    let latencies = vec![
        summarize("S warm launch first_page_painted (ms)", &s_launch_fp, 250.0),
        summarize(
            "S in-window nav first_page_painted (ms)",
            &s_inwin_fp,
            100.0,
        ),
        summarize("L warm launch first_page_painted (ms)", &l_fp, 200.0),
        summarize(
            "L in-window nav first_page_painted (ms)",
            &l_inwin_fp,
            200.0,
        ),
        summarize("L final_sorted_paint (ms)", &l_sort, 2500.0),
        summarize("L local filter final_sorted_paint (ms)", &l_filter, 120.0),
        summarize("UI WM_NULL responsiveness on L (ms)", &l_resp, 50.0),
        summarize(
            "Slow path parallel local S tab (ms)",
            &slow_parallel_s_ms,
            250.0,
        ),
        summarize(
            "Slow path UI WM_NULL escape responsiveness (ms)",
            &slow_ping_ms,
            100.0,
        ),
    ];

    let binary_metadata = collect_binary_metadata(exe)?;
    let machine = collect_machine_info();

    let report = FullBenchReport {
        exe: binary_metadata.path.clone(),
        binary_metadata,
        machine,
        latencies,
        s_settled_private_ws_mib: to_mib(s_mem.settled_private_ws),
        s_settled_private_bytes_mib: to_mib(s_mem.settled_private_bytes),
        l_settled_private_ws_mib: to_mib(l_mem.settled_private_ws),
        l_peak_private_bytes_mib: to_mib(l_mem.peak_private_bytes),
        ten_tabs_settled_private_ws_mib: ten_settled_pws,
        ten_tabs_peak_private_ws_mib: ten_peak_pws,
        ten_tabs_peak_private_bytes_mib: ten_peak_pb,
        idle_cpu_pct_of_one_core: idle_cpu,
        churn_pb_growth_mib: churn_pb,
        churn_handle_growth: churn_h,
        churn_gdi_growth: churn_gdi,
        churn_user_growth: churn_user,
        churn_exit_ms: churn_exit,
        churn_trace,
    };
    let json = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
    let json_path = out_dir.join("full_bench.json");
    fs::write(&json_path, json).map_err(|e| e.to_string())?;
    println!("Saved {}", json_path.display());
    Ok(())
}

const MIN_VALID_LC_HANDLES: u32 = 100;
const EXPLORER_SETTLE_WINDOW_MS: u64 = 1800;
const EXPLORER_SAMPLE_INTERVAL_MS: u64 = 100;
const MIN_PAIRED_TRIALS: usize = 10;

#[derive(Clone, Debug, Serialize)]
struct BinaryMetadata {
    path: String,
    size_bytes: u64,
    sha256: String,
}

#[derive(Clone, Debug, Serialize)]
struct MachineInfo {
    os_caption: String,
    os_version: String,
    os_build: String,
    arch: String,
    cpu_name: String,
    logical_cpus: usize,
    total_ram_bytes: Option<u64>,
    total_ram_gib: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum QualificationStatus {
    Pass,
    Fail,
    Inconclusive,
}

#[derive(Clone, Copy, Debug)]
struct ExplorerTrialResult {
    delta_settled_pws_mib: f64,
    delta_settled_pb_mib: f64,
    delta_peak_pws_mib: f64,
    delta_peak_pb_mib: f64,
    usable_ms: f64,
    sample_count: usize,
}

#[derive(Clone, Copy, Debug)]
struct LcTrialResult {
    settled_pws_mib: f64,
    settled_pb_mib: f64,
    peak_pws_mib: f64,
    peak_pb_mib: f64,
    usable_ms: f64,
}

#[derive(Clone, Debug, Serialize)]
struct ExplorerTrial {
    scenario: String,
    trial: usize,
    order: String,
    status: String,
    error: Option<String>,
    lc_settled_pws_mib: Option<f64>,
    lc_settled_pb_mib: Option<f64>,
    lc_peak_pws_mib: Option<f64>,
    lc_peak_pb_mib: Option<f64>,
    lc_usable_ms: Option<f64>,
    ex_delta_settled_pws_mib: Option<f64>,
    ex_delta_settled_pb_mib: Option<f64>,
    ex_delta_peak_pws_mib: Option<f64>,
    ex_delta_peak_pb_mib: Option<f64>,
    ex_usable_ms: Option<f64>,
    ex_sample_count: Option<usize>,
    paired_delta_settled_pws_mib: Option<f64>,
    paired_delta_settled_pb_mib: Option<f64>,
    paired_delta_peak_pws_mib: Option<f64>,
    paired_delta_peak_pb_mib: Option<f64>,
    paired_delta_usable_ms: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
struct MetricDistribution {
    n: usize,
    median: f64,
    iqr: f64,
    min: f64,
    max: f64,
}

#[derive(Clone, Debug, Serialize)]
struct ScenarioComparisonSummary {
    scenario: String,
    valid_trials: usize,
    failed_trials: usize,
    classification: QualificationStatus,
    classification_reasons: Vec<String>,
    pws_reduction_pct: Option<f64>,
    lc_settled_pws_mib: Option<MetricDistribution>,
    lc_settled_pb_mib: Option<MetricDistribution>,
    lc_peak_pws_mib: Option<MetricDistribution>,
    lc_peak_pb_mib: Option<MetricDistribution>,
    lc_usable_ms: Option<MetricDistribution>,
    ex_delta_settled_pws_mib: Option<MetricDistribution>,
    ex_delta_settled_pb_mib: Option<MetricDistribution>,
    ex_delta_peak_pws_mib: Option<MetricDistribution>,
    ex_delta_peak_pb_mib: Option<MetricDistribution>,
    ex_usable_ms: Option<MetricDistribution>,
    paired_delta_settled_pws_mib: Option<MetricDistribution>,
    paired_delta_settled_pb_mib: Option<MetricDistribution>,
    paired_delta_peak_pws_mib: Option<MetricDistribution>,
    paired_delta_peak_pb_mib: Option<MetricDistribution>,
    paired_delta_usable_ms: Option<MetricDistribution>,
    lc_settled_pws_mib_raw: Vec<f64>,
    lc_settled_pb_mib_raw: Vec<f64>,
    lc_peak_pws_mib_raw: Vec<f64>,
    lc_peak_pb_mib_raw: Vec<f64>,
    lc_usable_ms_raw: Vec<f64>,
    ex_delta_settled_pws_mib_raw: Vec<f64>,
    ex_delta_settled_pb_mib_raw: Vec<f64>,
    ex_delta_peak_pws_mib_raw: Vec<f64>,
    ex_delta_peak_pb_mib_raw: Vec<f64>,
    ex_usable_ms_raw: Vec<f64>,
    paired_delta_settled_pws_mib_raw: Vec<f64>,
    paired_delta_settled_pb_mib_raw: Vec<f64>,
    paired_delta_peak_pws_mib_raw: Vec<f64>,
    paired_delta_peak_pb_mib_raw: Vec<f64>,
    paired_delta_usable_ms_raw: Vec<f64>,
}

#[derive(Serialize)]
struct ExplorerCompareReport {
    binary_metadata: BinaryMetadata,
    machine: MachineInfo,
    generated_unix_secs: u64,
    overall_status: QualificationStatus,
    overall_reasons: Vec<String>,
    scenarios: Vec<ScenarioComparisonSummary>,
    trials: Vec<ExplorerTrial>,
    summary: Vec<String>,
}

/// Pure-Rust FIPS 180-4 SHA-256 implementation for release binary digest capture.
struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    const H0: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            state: Self::H0,
            buffer: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buffer[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buffer[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buffer[self.buf_len..64].fill(0);
            let block = self.buffer;
            self.compress(&block);
            self.buf_len = 0;
        }
        self.buffer[self.buf_len..56].fill(0);
        self.buffer[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buffer;
        self.compress(&block);

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for (&wi, &ki) in w.iter().zip(Self::K.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(ki)
                .wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        let vals = [a, b, c, d, e, f, g, h];
        for (dst, v) in self.state.iter_mut().zip(vals) {
            *dst = dst.wrapping_add(v);
        }
    }
}

#[cfg(test)]
fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize()
}

fn format_sha256_hex(digest: &[u8; 32]) -> String {
    let mut s = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{byte:02X}");
    }
    s
}

fn sha256_file_hex(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path)
        .map_err(|e| format!("failed to open {} for SHA-256: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("failed to read {} for SHA-256: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format_sha256_hex(&hasher.finalize()))
}

fn collect_binary_metadata(exe: &Path) -> Result<BinaryMetadata, String> {
    let canon = fs::canonicalize(exe)
        .map(|p| strip_extended_prefix(&p))
        .unwrap_or_else(|_| exe.to_path_buf());
    let meta = fs::metadata(&canon)
        .map_err(|e| format!("failed to stat binary {}: {e}", canon.display()))?;
    let sha256 = sha256_file_hex(&canon)?;
    Ok(BinaryMetadata {
        path: canon.display().to_string(),
        size_bytes: meta.len(),
        sha256,
    })
}

fn collect_machine_info() -> MachineInfo {
    let arch = std::env::consts::ARCH.to_string();
    let logical_cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(0);
    let mut info = MachineInfo {
        os_caption: std::env::consts::OS.to_string(),
        os_version: String::new(),
        os_build: String::new(),
        arch,
        cpu_name: std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_default(),
        logical_cpus,
        total_ram_bytes: None,
        total_ram_gib: None,
    };

    let ps = r#"
$os = Get-CimInstance Win32_OperatingSystem
$cs = Get-CimInstance Win32_ComputerSystem
$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
@{
    os_caption = [string]$os.Caption
    os_version = [string]$os.Version
    os_build = [string]$os.BuildNumber
    cpu_name = [string]$cpu.Name
    total_ram_bytes = [uint64]$cs.TotalPhysicalMemory
} | ConvertTo-Json -Compress
"#;
    if let Ok(out) = Command::new("powershell")
        .args(["-NoProfile", "-Command", ps])
        .output()
        && out.status.success()
    {
        let raw = String::from_utf8_lossy(&out.stdout);
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw.trim()) {
            if let Some(s) = v.get("os_caption").and_then(|x| x.as_str()) {
                info.os_caption = s.trim().to_string();
            }
            if let Some(s) = v.get("os_version").and_then(|x| x.as_str()) {
                info.os_version = s.trim().to_string();
            }
            if let Some(s) = v.get("os_build").and_then(|x| x.as_str()) {
                info.os_build = s.trim().to_string();
            }
            if let Some(s) = v.get("cpu_name").and_then(|x| x.as_str()) {
                info.cpu_name = s.trim().to_string();
            }
            if let Some(bytes) = v.get("total_ram_bytes").and_then(|x| x.as_u64()) {
                info.total_ram_bytes = Some(bytes);
                info.total_ram_gib = Some(bytes as f64 / (1024.0 * 1024.0 * 1024.0));
            }
        }
    }
    info
}

fn signed_delta_mib(after_bytes: u64, baseline_bytes: u64) -> f64 {
    (after_bytes as f64 - baseline_bytes as f64) / (1024.0 * 1024.0)
}

fn signed_paired_delta(lc_val: f64, explorer_val: f64) -> f64 {
    lc_val - explorer_val
}

fn strip_extended_prefix(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        p.to_path_buf()
    }
}

fn normalize_windows_path(raw: &str) -> Option<String> {
    let mut s = raw.trim().replace('/', "\\");
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| s.strip_prefix(r"\\?\unc\"))
    {
        s = format!(r"\\{rest}");
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        s = rest.to_string();
    }
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    Some(s.to_lowercase())
}

fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn url_to_windows_path(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if trimmed.len() < 7 || !trimmed[..7].eq_ignore_ascii_case("file://") {
        return None;
    }
    let after_scheme = &trimmed[7..];
    let decoded = percent_decode_utf8(after_scheme)?;
    let raw_path = if let Some(no_leading) = decoded.strip_prefix('/') {
        let b = no_leading.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            no_leading.to_string()
        } else {
            format!("\\\\{}", decoded.trim_start_matches('/'))
        }
    } else {
        format!("\\\\{decoded}")
    };
    normalize_windows_path(&raw_path)
}

fn canonicalize_fixture_targets(paths: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    if paths.is_empty() {
        return Err("fixture target paths cannot be empty".to_string());
    }
    paths
        .iter()
        .map(|p| {
            let canon = fs::canonicalize(p)
                .map_err(|e| format!("failed to canonicalize fixture path {}: {e}", p.display()))?;
            Ok(strip_extended_prefix(&canon))
        })
        .collect()
}

fn matches_fixture_target(
    location_url: Option<&str>,
    folder_path: Option<&str>,
    canonical_targets: &[PathBuf],
) -> bool {
    let normalized_targets: Vec<String> = canonical_targets
        .iter()
        .filter_map(|p| normalize_windows_path(&p.to_string_lossy()))
        .collect();
    if normalized_targets.is_empty() {
        return false;
    }
    if let Some(url) = location_url
        && let Some(np) = url_to_windows_path(url)
        && normalized_targets.iter().any(|t| t == &np)
    {
        return true;
    }
    if let Some(fp) = folder_path
        && let Some(np) = normalize_windows_path(fp)
        && normalized_targets.iter().any(|t| t == &np)
    {
        return true;
    }
    false
}

fn is_valid_mem_sample(sample: &MemSample) -> bool {
    sample.handles >= MIN_VALID_LC_HANDLES
        && sample.private_ws_bytes > 0
        && sample.private_bytes > 0
}

fn median_u64(vals: &[u64]) -> Option<u64> {
    if vals.is_empty() {
        return None;
    }
    let mut sorted = vals.to_vec();
    sorted.sort_unstable();
    Some(sorted[sorted.len() / 2])
}

fn summarize_lc_memory_samples(
    all_samples: &[MemSample],
    settled_samples: &[MemSample],
) -> Result<(u64, u64, u64, u64), String> {
    let valid_all: Vec<&MemSample> = all_samples
        .iter()
        .filter(|s| is_valid_mem_sample(s))
        .collect();
    let valid_settled: Vec<&MemSample> = settled_samples
        .iter()
        .filter(|s| is_valid_mem_sample(s))
        .collect();
    if valid_all.is_empty() || valid_settled.is_empty() {
        return Err("missing valid memory sample".to_string());
    }

    let settled_pws_vals: Vec<u64> = valid_settled.iter().map(|s| s.private_ws_bytes).collect();
    let settled_pb_vals: Vec<u64> = valid_settled.iter().map(|s| s.private_bytes).collect();
    let settled_pws =
        median_u64(&settled_pws_vals).ok_or_else(|| "missing valid memory sample".to_string())?;
    let settled_pb =
        median_u64(&settled_pb_vals).ok_or_else(|| "missing valid memory sample".to_string())?;
    let peak_pws = valid_all
        .iter()
        .map(|s| s.private_ws_bytes)
        .max()
        .ok_or_else(|| "missing valid memory sample".to_string())?;
    let peak_pb = valid_all
        .iter()
        .map(|s| s.private_bytes)
        .max()
        .ok_or_else(|| "missing valid memory sample".to_string())?;
    Ok((settled_pws, settled_pb, peak_pws, peak_pb))
}

fn summarize_explorer_memory_samples(
    samples: &[(u64, u64)],
) -> Result<(u64, u64, u64, u64), String> {
    let valid: Vec<(u64, u64)> = samples
        .iter()
        .copied()
        .filter(|&(pws, pb)| pws > 0 && pb > 0)
        .collect();
    if valid.is_empty() {
        return Err("missing valid memory sample".to_string());
    }
    let pws_vals: Vec<u64> = valid.iter().map(|s| s.0).collect();
    let pb_vals: Vec<u64> = valid.iter().map(|s| s.1).collect();
    let settled_pws =
        median_u64(&pws_vals).ok_or_else(|| "missing valid memory sample".to_string())?;
    let settled_pb =
        median_u64(&pb_vals).ok_or_else(|| "missing valid memory sample".to_string())?;
    let peak_pws = pws_vals
        .into_iter()
        .max()
        .ok_or_else(|| "missing valid memory sample".to_string())?;
    let peak_pb = pb_vals
        .into_iter()
        .max()
        .ok_or_else(|| "missing valid memory sample".to_string())?;
    Ok((settled_pws, settled_pb, peak_pws, peak_pb))
}

fn verify_opened_windows_match_targets(
    stdout: &str,
    canonical_targets: &[PathBuf],
) -> Result<usize, String> {
    let mut verified = 0usize;
    for line in stdout.lines() {
        if let Some(rest) = line.trim().strip_prefix("OWNED_WINDOW=") {
            let mut parts = rest.splitn(2, '\t');
            let url = parts.next().filter(|s| !s.is_empty());
            let folder_path = parts.next().filter(|s| !s.is_empty());
            if !matches_fixture_target(url, folder_path, canonical_targets) {
                return Err(format!(
                    "Explorer reported non-fixture window ownership: url={url:?}, path={folder_path:?}"
                ));
            }
            verified += 1;
        }
    }
    if verified != canonical_targets.len() {
        return Err(format!(
            "verified {verified} fixture-owned Explorer windows, expected {}",
            canonical_targets.len()
        ));
    }
    Ok(verified)
}

fn parse_explorer_launch_output(
    stdout: &str,
    expected_count: usize,
) -> Result<(f64, usize), String> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with("USABLE_MS=") {
            continue;
        }
        let mut usable_ms: Option<f64> = None;
        let mut opened: Option<usize> = None;
        let mut timed_out: Option<u32> = None;
        for part in trimmed.split(';') {
            if let Some(val) = part.strip_prefix("USABLE_MS=") {
                usable_ms = val.trim().parse::<f64>().ok();
            } else if let Some(val) = part.strip_prefix("OPENED=") {
                opened = val.trim().parse::<usize>().ok();
            } else if let Some(val) = part.strip_prefix("TIMED_OUT=") {
                timed_out = val.trim().parse::<u32>().ok();
            }
        }
        if timed_out == Some(1) {
            return Err(format!(
                "Explorer launch timed out (opened {} of {expected_count} expected fixture windows)",
                opened.unwrap_or(0)
            ));
        }
        let opened_count = opened
            .ok_or_else(|| format!("Explorer output missing valid OPENED= count: {trimmed}"))?;
        if opened_count != expected_count {
            return Err(format!(
                "Explorer opened {opened_count} windows, expected {expected_count}"
            ));
        }
        let ms = usable_ms
            .ok_or_else(|| format!("Explorer output missing valid USABLE_MS=: {trimmed}"))?;
        if !ms.is_finite() || ms <= 0.0 {
            return Err(format!("Explorer reported invalid USABLE_MS={ms}"));
        }
        return Ok((ms, opened_count));
    }
    Err(format!(
        "Explorer PowerShell output missing USABLE_MS/OPENED status line: {}",
        stdout.trim()
    ))
}

fn sum_explorer_memory() -> Result<(u64, u64), String> {
    let mut total_pws = 0u64;
    let mut total_pb = 0u64;
    let mut count = 0usize;
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
            .map_err(|e| format!("CreateToolhelp32Snapshot failed: {e}"))?;
        let mut pe = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut pe).is_ok() {
            loop {
                let len = pe
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(pe.szExeFile.len());
                let name = String::from_utf16_lossy(&pe.szExeFile[..len]);
                if name.eq_ignore_ascii_case("explorer.exe")
                    && let Ok(hp) = OpenProcess(
                        PROCESS_QUERY_INFORMATION | PROCESS_VM_READ,
                        false,
                        pe.th32ProcessID,
                    )
                {
                    let mut pmc = PROCESS_MEMORY_COUNTERS_EX2 {
                        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
                        ..Default::default()
                    };
                    if GetProcessMemoryInfo(
                        hp,
                        &mut pmc as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
                        pmc.cb,
                    )
                    .is_ok()
                    {
                        total_pws = total_pws.saturating_add(pmc.PrivateWorkingSetSize as u64);
                        total_pb = total_pb.saturating_add(pmc.PrivateUsage as u64);
                        count += 1;
                    }
                    let _ = CloseHandle(hp);
                }
                if Process32NextW(snap, &mut pe).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    if count == 0 {
        return Err("no readable explorer.exe process found".to_string());
    }
    Ok((total_pws, total_pb))
}

fn list_explorer_window_hwnds() -> Result<Vec<i64>, String> {
    let out = Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            "(New-Object -ComObject Shell.Application).Windows() | ForEach-Object { $_.HWND }",
        ])
        .output()
        .map_err(|e| format!("failed to enumerate baseline Explorer windows: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "baseline Explorer enumeration exited with {}: {}",
            out.status,
            stderr.trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.trim().parse::<i64>().ok())
        .collect())
}

fn build_ps_ownership_helpers(baseline_hwnds: &[i64], targets: &[PathBuf]) -> String {
    let baseline_ps = baseline_hwnds
        .iter()
        .map(|h| h.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let targets_ps = targets
        .iter()
        .map(|p| format!("'{}'", p.display().to_string().replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"
$base = @({baseline_ps})
$targets = @({targets_ps})
function Normalize-FixturePath([string]$p) {{
    if ([string]::IsNullOrWhiteSpace($p)) {{ return $null }}
    $s = $p.Trim().Replace('/', [char]92)
    if ($s.StartsWith('\\?\UNC\', [System.StringComparison]::OrdinalIgnoreCase)) {{
        $s = '\\' + $s.Substring(8)
    }} elseif ($s.StartsWith('\\?\', [System.StringComparison]::OrdinalIgnoreCase)) {{
        $s = $s.Substring(4)
    }}
    try {{
        $full = [System.IO.Path]::GetFullPath($s)
        if ($full.Length -gt 3) {{ $full = $full.TrimEnd([char]92) }}
        return $full.ToLowerInvariant()
    }} catch {{
        return $null
    }}
}}
$normTargets = @($targets | ForEach-Object {{ Normalize-FixturePath $_ }} | Where-Object {{ $null -ne $_ }})
function Test-FixtureWindow($w) {{
    try {{
        if ($base -contains [int64]$w.HWND) {{ return $false }}
    }} catch {{
        return $false
    }}
    try {{
        $locUrl = [string]$w.LocationURL
        if (-not [string]::IsNullOrWhiteSpace($locUrl)) {{
            $uri = $null
            if ([System.Uri]::TryCreate($locUrl, [System.UriKind]::Absolute, [ref]$uri) -and $uri.IsFile) {{
                $np = Normalize-FixturePath $uri.LocalPath
                if ($null -ne $np -and ($normTargets -contains $np)) {{ return $true }}
            }}
        }}
    }} catch {{}}
    try {{
        $docPath = [string]$w.Document.Folder.Self.Path
        $np = Normalize-FixturePath $docPath
        if ($null -ne $np -and ($normTargets -contains $np)) {{ return $true }}
    }} catch {{}}
    return $false
}}
"#
    )
}

fn cleanup_explorer_fixture_windows(baseline_hwnds: &[i64], canonical_targets: &[PathBuf]) {
    let helpers = build_ps_ownership_helpers(baseline_hwnds, canonical_targets);
    // Safely close ONLY windows opened during this trial whose LocationURL or
    // Document.Folder.Self.Path matches one of this trial's canonicalized fixture targets.
    let cleanup_script = format!(
        r#"
{helpers}
$shell = New-Object -ComObject Shell.Application
foreach ($w in @($shell.Windows() | Where-Object {{ ($base -notcontains [int64]$_.HWND) -and (Test-FixtureWindow $_) }})) {{
    try {{ $w.Quit() }} catch {{}}
}}
Start-Sleep -Milliseconds 800
"#
    );
    let _ = Command::new("powershell")
        .args(["-NoProfile", "-Command", &cleanup_script])
        .output();
}

fn run_explorer_trial(paths: &[PathBuf]) -> Result<ExplorerTrialResult, String> {
    let canonical_targets = canonicalize_fixture_targets(paths)?;
    let baseline_hwnds = list_explorer_window_hwnds()?;

    // Measure baseline Explorer memory across 3 quick samples and take the median.
    let mut base_pws_samples = Vec::with_capacity(3);
    let mut base_pb_samples = Vec::with_capacity(3);
    for idx in 0..3 {
        let (pws, pb) = sum_explorer_memory()?;
        base_pws_samples.push(pws);
        base_pb_samples.push(pb);
        if idx < 2 {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let base_pws = median_u64(&base_pws_samples)
        .ok_or_else(|| "missing valid Explorer baseline memory sample".to_string())?;
    let base_pb = median_u64(&base_pb_samples)
        .ok_or_else(|| "missing valid Explorer baseline memory sample".to_string())?;

    let helpers = build_ps_ownership_helpers(&baseline_hwnds, &canonical_targets);
    let script = format!(
        r#"
{helpers}
$shell = New-Object -ComObject Shell.Application
$sw = [System.Diagnostics.Stopwatch]::StartNew()
foreach ($t in $targets) {{
    Start-Process explorer.exe -ArgumentList "`"$t`""
}}
$deadline = (Get-Date).AddSeconds(20)
$openedCount = 0
$timedOut = 1
while ((Get-Date) -lt $deadline) {{
    $wins = @($shell.Windows() | Where-Object {{ ($base -notcontains [int64]$_.HWND) -and (Test-FixtureWindow $_) }})
    $openedCount = $wins.Count
    if ($wins.Count -ge $targets.Count) {{
        $ready = $true
        foreach ($w in $wins) {{
            try {{
                if ($w.Busy) {{ $ready = $false; break }}
            }} catch {{ $ready = $false; break }}
        }}
        if ($ready) {{
            $timedOut = 0
            break
        }}
    }}
    Start-Sleep -Milliseconds 25
}}
$sw.Stop()
foreach ($w in $wins) {{
    $u = ""
    $fp = ""
    try {{ $u = [string]$w.LocationURL }} catch {{}}
    try {{ $fp = [string]$w.Document.Folder.Self.Path }} catch {{}}
    Write-Output ("OWNED_WINDOW=" + $u + "`t" + $fp)
}}
Write-Output ("USABLE_MS=" + [math]::Round($sw.Elapsed.TotalMilliseconds, 2) + ";OPENED=" + $openedCount + ";TIMED_OUT=" + $timedOut)
"#
    );

    let out = Command::new("powershell")
        .args(["-NoProfile", "-Command", &script])
        .output();

    let result = match out {
        Err(e) => Err(format!("failed to invoke Explorer launch script: {e}")),
        Ok(out) => {
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                Err(format!(
                    "Explorer launch PowerShell exited with {}: {}",
                    out.status,
                    stderr.trim()
                ))
            } else {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let (usable_ms, _opened) = parse_explorer_launch_output(&stdout, paths.len())?;
                verify_opened_windows_match_targets(&stdout, &canonical_targets)?;

                // Sample Explorer memory across a 1800ms settled window (multiple samples at 100ms).
                let mut mem_samples = Vec::new();
                let sample_start = Instant::now();
                let window_dur = Duration::from_millis(EXPLORER_SETTLE_WINDOW_MS);
                loop {
                    if let Ok(sample) = sum_explorer_memory() {
                        mem_samples.push(sample);
                    }
                    if sample_start.elapsed() >= window_dur {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(EXPLORER_SAMPLE_INTERVAL_MS));
                }
                let (settled_pws, settled_pb, peak_pws, peak_pb) =
                    summarize_explorer_memory_samples(&mem_samples)?;
                Ok(ExplorerTrialResult {
                    delta_settled_pws_mib: signed_delta_mib(settled_pws, base_pws),
                    delta_settled_pb_mib: signed_delta_mib(settled_pb, base_pb),
                    delta_peak_pws_mib: signed_delta_mib(peak_pws, base_pws),
                    delta_peak_pb_mib: signed_delta_mib(peak_pb, base_pb),
                    usable_ms,
                    sample_count: mem_samples.len(),
                })
            }
        }
    };

    cleanup_explorer_fixture_windows(&baseline_hwnds, &canonical_targets);
    result
}

fn run_lc_paired_trial(
    exe: &Path,
    root: &Path,
    paths: &[PathBuf],
) -> Result<LcTrialResult, String> {
    if paths.is_empty() {
        return Err("lc paired trial requires at least one path".to_string());
    }
    let mfile = root.join("paired_lc.jsonl");
    let afile = root.join("paired_lc.actions");
    let _ = fs::remove_file(&mfile);
    let _ = fs::remove_file(&afile);

    let mut actions = String::from("wait_settled\n");
    for p in paths.iter().skip(1) {
        actions.push_str(&format!("newtab:{}\nwait_settled\n", p.display()));
    }
    actions.push_str("mark:final_tab_settled\n");
    // Hold open ~1800ms (36 * 50ms bench timer ticks) so settled memory is sampled over a full window.
    for _ in 0..36 {
        actions.push_str("noop\n");
    }
    actions.push_str("quit\n");
    fs::write(&afile, &actions).map_err(|e| e.to_string())?;

    let settings = TestSettings::new()?;
    let mut cmd = lc_command(exe, &paths[0], &mfile, &settings);
    cmd.arg("--bench-actions-file").arg(&afile);

    let t0 = Instant::now();
    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let pid = child.id();

    let mut all_samples = Vec::new();
    let mut settled_samples = Vec::new();
    let mut final_tab_painted = false;
    let mut usable_ms: Option<f64> = None;
    let expected_tab = paths.len() as u64;

    loop {
        if let Some(s) = sample_child_memory(&child)
            && is_valid_mem_sample(&s)
        {
            all_samples.push(s);
            if final_tab_painted && usable_ms.is_some() {
                settled_samples.push(s);
            }
        }

        if usable_ms.is_none()
            && let Ok(events) = parse_metrics_file(&mfile)
        {
            if !final_tab_painted
                && events
                    .iter()
                    .any(|e| e.event == "final_sorted_paint" && e.tab_id == Some(expected_tab))
            {
                final_tab_painted = true;
            }
            if final_tab_painted && let Some(hwnd) = find_visible_hwnd_for_pid(pid) {
                let mut res_ptr = 0usize;
                let ok = unsafe {
                    SendMessageTimeoutW(
                        hwnd,
                        WM_NULL,
                        WPARAM(0),
                        LPARAM(0),
                        SMTO_ABORTIFHUNG | SMTO_BLOCK,
                        5000,
                        Some(&mut res_ptr),
                    )
                };
                if ok.0 != 0 {
                    usable_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
                    if let Some(s) = sample_child_memory(&child)
                        && is_valid_mem_sample(&s)
                    {
                        all_samples.push(s);
                        settled_samples.push(s);
                    }
                }
            }
        }

        if let Ok(Some(st)) = child.try_wait() {
            if !st.success() {
                let _ = fs::remove_file(&mfile);
                let _ = fs::remove_file(&afile);
                return Err(format!("lc paired trial exited {st}"));
            }
            break;
        }
        if t0.elapsed() > Duration::from_secs(30) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = fs::remove_file(&mfile);
            let _ = fs::remove_file(&afile);
            return Err("lc paired trial timed out".to_string());
        }
        let poll_ms = if usable_ms.is_some() { 50 } else { 20 };
        std::thread::sleep(Duration::from_millis(poll_ms));
    }
    let _ = fs::remove_file(&mfile);
    let _ = fs::remove_file(&afile);

    let usable_ms = usable_ms.ok_or_else(|| {
        "final tab did not reach settled UI/paint readiness (missing final_sorted_paint or responsive window)".to_string()
    })?;
    let (settled_pws, settled_pb, peak_pws, peak_pb) =
        summarize_lc_memory_samples(&all_samples, &settled_samples)?;

    Ok(LcTrialResult {
        settled_pws_mib: to_mib(settled_pws),
        settled_pb_mib: to_mib(settled_pb),
        peak_pws_mib: to_mib(peak_pws),
        peak_pb_mib: to_mib(peak_pb),
        usable_ms,
    })
}

fn median_of(vals: &[f64]) -> f64 {
    let mut v = vals.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    if v.is_empty() { 0.0 } else { v[v.len() / 2] }
}

fn summarize_distribution(vals: &[f64]) -> Option<MetricDistribution> {
    if vals.is_empty() {
        return None;
    }
    let mut sorted = vals.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n = sorted.len();
    let median = sorted[n / 2];
    let q25_idx = ((0.25 * n as f64).ceil() as usize)
        .saturating_sub(1)
        .min(n - 1);
    let q75_idx = ((0.75 * n as f64).ceil() as usize)
        .saturating_sub(1)
        .min(n - 1);
    let iqr = sorted[q75_idx] - sorted[q25_idx];
    Some(MetricDistribution {
        n,
        median,
        iqr,
        min: sorted[0],
        max: sorted[n - 1],
    })
}

fn classify_scenario_comparison(
    scenario: &str,
    valid_trials: usize,
    failed_trials: usize,
    lc_pws: &[f64],
    ex_pws: &[f64],
    paired_pws: &[f64],
    paired_ms: &[f64],
) -> (QualificationStatus, Vec<String>) {
    let mut inconclusive_reasons = Vec::new();
    if failed_trials > 0 || valid_trials < MIN_PAIRED_TRIALS {
        inconclusive_reasons.push(format!(
            "incomplete paired sample: {valid_trials} valid, {failed_trials} failed (requires {MIN_PAIRED_TRIALS} valid paired trials)"
        ));
    }

    let Some(lc_pws_dist) = summarize_distribution(lc_pws) else {
        inconclusive_reasons.push("missing LightCommander PrivateWS trials".to_string());
        return (QualificationStatus::Inconclusive, inconclusive_reasons);
    };
    let Some(ex_pws_dist) = summarize_distribution(ex_pws) else {
        inconclusive_reasons.push("missing Explorer PrivateWS trials".to_string());
        return (QualificationStatus::Inconclusive, inconclusive_reasons);
    };
    let Some(paired_pws_dist) = summarize_distribution(paired_pws) else {
        inconclusive_reasons.push("missing paired PrivateWS deltas".to_string());
        return (QualificationStatus::Inconclusive, inconclusive_reasons);
    };
    let Some(paired_ms_dist) = summarize_distribution(paired_ms) else {
        inconclusive_reasons.push("missing paired usable latency deltas".to_string());
        return (QualificationStatus::Inconclusive, inconclusive_reasons);
    };

    if ex_pws_dist.min <= 0.0 || ex_pws_dist.median <= 0.5 {
        inconclusive_reasons.push(format!(
            "Explorer memory reuse or non-positive baseline delta (min={:.2} MiB, median={:.2} MiB)",
            ex_pws_dist.min, ex_pws_dist.median
        ));
    }
    if paired_pws_dist.min < 0.0 && paired_pws_dist.max > 0.0 {
        inconclusive_reasons.push(format!(
            "paired PrivateWS deltas (LC - Explorer) changed sign across trials (min={:+.2} MiB, max={:+.2} MiB)",
            paired_pws_dist.min, paired_pws_dist.max
        ));
    }
    if paired_ms_dist.min < 0.0 && paired_ms_dist.max > 0.0 {
        inconclusive_reasons.push(format!(
            "paired usable latency deltas (LC - Explorer) changed sign across trials (min={:+.1} ms, max={:+.1} ms)",
            paired_ms_dist.min, paired_ms_dist.max
        ));
    }
    if paired_pws_dist.iqr >= paired_pws_dist.median.abs() {
        inconclusive_reasons.push(format!(
            "PrivateWS dispersion (IQR={:.2} MiB) is comparable to or exceeds |median delta| ({:.2} MiB)",
            paired_pws_dist.iqr,
            paired_pws_dist.median.abs()
        ));
    }
    if paired_ms_dist.iqr >= paired_ms_dist.median.abs() {
        inconclusive_reasons.push(format!(
            "latency dispersion (IQR={:.1} ms) is comparable to or exceeds |median delta| ({:.1} ms)",
            paired_ms_dist.iqr,
            paired_ms_dist.median.abs()
        ));
    }

    if !inconclusive_reasons.is_empty() {
        return (QualificationStatus::Inconclusive, inconclusive_reasons);
    }

    let mut fail_reasons = Vec::new();
    let reduction_pct = ((ex_pws_dist.median - lc_pws_dist.median) / ex_pws_dist.median) * 100.0;
    if scenario == "S" {
        if reduction_pct < 25.0 {
            fail_reasons.push(format!(
                "S median PrivateWS reduction {reduction_pct:.1}% is below spec >=25.0% target"
            ));
        }
    } else if paired_pws_dist.median >= 0.0 {
        fail_reasons.push(format!(
            "{scenario} median paired PrivateWS delta (LC - Explorer) is {:+.2} MiB (expected < 0)",
            paired_pws_dist.median
        ));
    }

    if paired_ms_dist.median > 0.0 {
        fail_reasons.push(format!(
            "{scenario} median paired usable latency delta (LC - Explorer) is {:+.1} ms (LC slower than Explorer)",
            paired_ms_dist.median
        ));
    }

    if !fail_reasons.is_empty() {
        return (QualificationStatus::Fail, fail_reasons);
    }

    (
        QualificationStatus::Pass,
        vec![format!(
            "{scenario} met criteria: PrivateWS reduction {reduction_pct:.1}%, paired PrivateWS median {:+.2} MiB, paired latency median {:+.1} ms",
            paired_pws_dist.median, paired_ms_dist.median
        )],
    )
}

fn run_explorer_compare(
    exe: &Path,
    existing_root: Option<PathBuf>,
    out_dir: &Path,
) -> Result<(), String> {
    if !exe.exists() {
        return Err(format!("Executable not found: {}", exe.display()));
    }
    fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let binary_metadata = collect_binary_metadata(exe)?;
    let machine = collect_machine_info();
    let (root, own_root) = match existing_root {
        Some(r) => {
            ensure_s_multi_in_root(&r)?;
            (r, false)
        }
        None => {
            let r = default_fixture_root();
            generate_fixtures(&r, true, true)?;
            (r, true)
        }
    };

    let s_paths = vec![root.join("S")];
    let l_paths = vec![root.join("L")];
    let mut ten_paths = vec![root.join("S")];
    for i in 2..=10 {
        ten_paths.push(root.join(format!("S{i}")));
    }

    let scenarios: Vec<(&str, Vec<PathBuf>)> =
        vec![("S", s_paths), ("L", l_paths), ("10Tabs", ten_paths)];
    let mut trials = Vec::new();
    let mut scenario_summaries = Vec::new();
    let mut summary = Vec::new();

    for (name, paths) in scenarios {
        let mut lc_settled_pws_raw = Vec::new();
        let mut lc_settled_pb_raw = Vec::new();
        let mut lc_peak_pws_raw = Vec::new();
        let mut lc_peak_pb_raw = Vec::new();
        let mut lc_ms_raw = Vec::new();
        let mut ex_settled_pws_raw = Vec::new();
        let mut ex_settled_pb_raw = Vec::new();
        let mut ex_peak_pws_raw = Vec::new();
        let mut ex_peak_pb_raw = Vec::new();
        let mut ex_ms_raw = Vec::new();
        let mut paired_settled_pws_raw = Vec::new();
        let mut paired_settled_pb_raw = Vec::new();
        let mut paired_peak_pws_raw = Vec::new();
        let mut paired_peak_pb_raw = Vec::new();
        let mut paired_ms_raw = Vec::new();
        let mut failed_trials = 0usize;

        for t in 1..=MIN_PAIRED_TRIALS {
            let order = if t % 2 == 1 {
                "LC_FIRST"
            } else {
                "EXPLORER_FIRST"
            };
            let pair_res: Result<(LcTrialResult, ExplorerTrialResult), String> = if t % 2 == 1 {
                run_lc_paired_trial(exe, &root, &paths)
                    .and_then(|lc| run_explorer_trial(&paths).map(|ex| (lc, ex)))
            } else {
                run_explorer_trial(&paths)
                    .and_then(|ex| run_lc_paired_trial(exe, &root, &paths).map(|lc| (lc, ex)))
            };

            match pair_res {
                Ok((lc, ex)) => {
                    let pd_settled_pws =
                        signed_paired_delta(lc.settled_pws_mib, ex.delta_settled_pws_mib);
                    let pd_settled_pb =
                        signed_paired_delta(lc.settled_pb_mib, ex.delta_settled_pb_mib);
                    let pd_peak_pws = signed_paired_delta(lc.peak_pws_mib, ex.delta_peak_pws_mib);
                    let pd_peak_pb = signed_paired_delta(lc.peak_pb_mib, ex.delta_peak_pb_mib);
                    let pd_ms = signed_paired_delta(lc.usable_ms, ex.usable_ms);

                    lc_settled_pws_raw.push(lc.settled_pws_mib);
                    lc_settled_pb_raw.push(lc.settled_pb_mib);
                    lc_peak_pws_raw.push(lc.peak_pws_mib);
                    lc_peak_pb_raw.push(lc.peak_pb_mib);
                    lc_ms_raw.push(lc.usable_ms);

                    ex_settled_pws_raw.push(ex.delta_settled_pws_mib);
                    ex_settled_pb_raw.push(ex.delta_settled_pb_mib);
                    ex_peak_pws_raw.push(ex.delta_peak_pws_mib);
                    ex_peak_pb_raw.push(ex.delta_peak_pb_mib);
                    ex_ms_raw.push(ex.usable_ms);

                    paired_settled_pws_raw.push(pd_settled_pws);
                    paired_settled_pb_raw.push(pd_settled_pb);
                    paired_peak_pws_raw.push(pd_peak_pws);
                    paired_peak_pb_raw.push(pd_peak_pb);
                    paired_ms_raw.push(pd_ms);

                    trials.push(ExplorerTrial {
                        scenario: name.to_string(),
                        trial: t,
                        order: order.to_string(),
                        status: "OK".to_string(),
                        error: None,
                        lc_settled_pws_mib: Some(lc.settled_pws_mib),
                        lc_settled_pb_mib: Some(lc.settled_pb_mib),
                        lc_peak_pws_mib: Some(lc.peak_pws_mib),
                        lc_peak_pb_mib: Some(lc.peak_pb_mib),
                        lc_usable_ms: Some(lc.usable_ms),
                        ex_delta_settled_pws_mib: Some(ex.delta_settled_pws_mib),
                        ex_delta_settled_pb_mib: Some(ex.delta_settled_pb_mib),
                        ex_delta_peak_pws_mib: Some(ex.delta_peak_pws_mib),
                        ex_delta_peak_pb_mib: Some(ex.delta_peak_pb_mib),
                        ex_usable_ms: Some(ex.usable_ms),
                        ex_sample_count: Some(ex.sample_count),
                        paired_delta_settled_pws_mib: Some(pd_settled_pws),
                        paired_delta_settled_pb_mib: Some(pd_settled_pb),
                        paired_delta_peak_pws_mib: Some(pd_peak_pws),
                        paired_delta_peak_pb_mib: Some(pd_peak_pb),
                        paired_delta_usable_ms: Some(pd_ms),
                    });
                }
                Err(err) => {
                    failed_trials += 1;
                    eprintln!("[{name} trial {t}] FAILED: {err}");
                    trials.push(ExplorerTrial {
                        scenario: name.to_string(),
                        trial: t,
                        order: order.to_string(),
                        status: "FAILED".to_string(),
                        error: Some(err),
                        lc_settled_pws_mib: None,
                        lc_settled_pb_mib: None,
                        lc_peak_pws_mib: None,
                        lc_peak_pb_mib: None,
                        lc_usable_ms: None,
                        ex_delta_settled_pws_mib: None,
                        ex_delta_settled_pb_mib: None,
                        ex_delta_peak_pws_mib: None,
                        ex_delta_peak_pb_mib: None,
                        ex_usable_ms: None,
                        ex_sample_count: None,
                        paired_delta_settled_pws_mib: None,
                        paired_delta_settled_pb_mib: None,
                        paired_delta_peak_pws_mib: None,
                        paired_delta_peak_pb_mib: None,
                        paired_delta_usable_ms: None,
                    });
                }
            }
        }

        let valid_trials = lc_settled_pws_raw.len();
        let (classification, classification_reasons) = classify_scenario_comparison(
            name,
            valid_trials,
            failed_trials,
            &lc_settled_pws_raw,
            &ex_settled_pws_raw,
            &paired_settled_pws_raw,
            &paired_ms_raw,
        );
        let lc_med_pws = median_of(&lc_settled_pws_raw);
        let ex_med_pws = median_of(&ex_settled_pws_raw);
        let pws_reduction_pct = if valid_trials > 0 && ex_med_pws > 0.001 {
            Some(((ex_med_pws - lc_med_pws) / ex_med_pws) * 100.0)
        } else {
            None
        };

        let line = format!(
            "{name} [{classification:?}] (valid={valid_trials}, failed={failed_trials}): LC settled PrivateWS={lc_med_pws:.2} MiB (peak={:.2}, PrivateBytes={:.2}/{:.2}, usable={:.1} ms) vs Explorer delta PrivateWS={ex_med_pws:+.2} MiB (peak={:+.2}, PrivateBytes={:+.2}/{:+.2}, usable={:.1} ms) | Paired (LC-Ex) PrivateWS={:+.2} MiB | {}",
            median_of(&lc_peak_pws_raw),
            median_of(&lc_settled_pb_raw),
            median_of(&lc_peak_pb_raw),
            median_of(&lc_ms_raw),
            median_of(&ex_peak_pws_raw),
            median_of(&ex_settled_pb_raw),
            median_of(&ex_peak_pb_raw),
            median_of(&ex_ms_raw),
            median_of(&paired_settled_pws_raw),
            classification_reasons.join("; ")
        );
        println!("{line}");
        summary.push(line);

        scenario_summaries.push(ScenarioComparisonSummary {
            scenario: name.to_string(),
            valid_trials,
            failed_trials,
            classification,
            classification_reasons,
            pws_reduction_pct,
            lc_settled_pws_mib: summarize_distribution(&lc_settled_pws_raw),
            lc_settled_pb_mib: summarize_distribution(&lc_settled_pb_raw),
            lc_peak_pws_mib: summarize_distribution(&lc_peak_pws_raw),
            lc_peak_pb_mib: summarize_distribution(&lc_peak_pb_raw),
            lc_usable_ms: summarize_distribution(&lc_ms_raw),
            ex_delta_settled_pws_mib: summarize_distribution(&ex_settled_pws_raw),
            ex_delta_settled_pb_mib: summarize_distribution(&ex_settled_pb_raw),
            ex_delta_peak_pws_mib: summarize_distribution(&ex_peak_pws_raw),
            ex_delta_peak_pb_mib: summarize_distribution(&ex_peak_pb_raw),
            ex_usable_ms: summarize_distribution(&ex_ms_raw),
            paired_delta_settled_pws_mib: summarize_distribution(&paired_settled_pws_raw),
            paired_delta_settled_pb_mib: summarize_distribution(&paired_settled_pb_raw),
            paired_delta_peak_pws_mib: summarize_distribution(&paired_peak_pws_raw),
            paired_delta_peak_pb_mib: summarize_distribution(&paired_peak_pb_raw),
            paired_delta_usable_ms: summarize_distribution(&paired_ms_raw),
            lc_settled_pws_mib_raw: lc_settled_pws_raw,
            lc_settled_pb_mib_raw: lc_settled_pb_raw,
            lc_peak_pws_mib_raw: lc_peak_pws_raw,
            lc_peak_pb_mib_raw: lc_peak_pb_raw,
            lc_usable_ms_raw: lc_ms_raw,
            ex_delta_settled_pws_mib_raw: ex_settled_pws_raw,
            ex_delta_settled_pb_mib_raw: ex_settled_pb_raw,
            ex_delta_peak_pws_mib_raw: ex_peak_pws_raw,
            ex_delta_peak_pb_mib_raw: ex_peak_pb_raw,
            ex_usable_ms_raw: ex_ms_raw,
            paired_delta_settled_pws_mib_raw: paired_settled_pws_raw,
            paired_delta_settled_pb_mib_raw: paired_settled_pb_raw,
            paired_delta_peak_pws_mib_raw: paired_peak_pws_raw,
            paired_delta_peak_pb_mib_raw: paired_peak_pb_raw,
            paired_delta_usable_ms_raw: paired_ms_raw,
        });
    }

    let overall_status = if scenario_summaries
        .iter()
        .any(|s| s.classification == QualificationStatus::Fail)
    {
        QualificationStatus::Fail
    } else if scenario_summaries
        .iter()
        .any(|s| s.classification == QualificationStatus::Inconclusive)
    {
        QualificationStatus::Inconclusive
    } else {
        QualificationStatus::Pass
    };
    let overall_reasons: Vec<String> = scenario_summaries
        .iter()
        .map(|s| {
            format!(
                "{}: {:?} ({})",
                s.scenario,
                s.classification,
                s.classification_reasons.join("; ")
            )
        })
        .collect();

    let generated_unix_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let report = ExplorerCompareReport {
        binary_metadata,
        machine,
        generated_unix_secs,
        overall_status,
        overall_reasons,
        scenarios: scenario_summaries,
        trials,
        summary,
    };
    let json = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
    let json_path = out_dir.join("explorer_compare.json");
    fs::write(&json_path, &json).map_err(|e| e.to_string())?;

    let mut csv = String::from(
        "scenario,trial,order,status,error,lc_settled_pws_mib,lc_settled_pb_mib,lc_peak_pws_mib,lc_peak_pb_mib,lc_usable_ms,ex_delta_settled_pws_mib,ex_delta_settled_pb_mib,ex_delta_peak_pws_mib,ex_delta_peak_pb_mib,ex_usable_ms,paired_delta_settled_pws_mib,paired_delta_settled_pb_mib,paired_delta_peak_pws_mib,paired_delta_peak_pb_mib,paired_delta_usable_ms\n",
    );
    let fmt_opt = |v: Option<f64>, prec: usize| -> String {
        v.map(|x| format!("{x:.prec$}")).unwrap_or_default()
    };
    for tr in &report.trials {
        let err_escaped = tr.error.as_deref().unwrap_or("").replace('"', "\"\"");
        csv.push_str(&format!(
            "{},{},{},{},\"{}\",{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}\n",
            tr.scenario,
            tr.trial,
            tr.order,
            tr.status,
            err_escaped,
            fmt_opt(tr.lc_settled_pws_mib, 3),
            fmt_opt(tr.lc_settled_pb_mib, 3),
            fmt_opt(tr.lc_peak_pws_mib, 3),
            fmt_opt(tr.lc_peak_pb_mib, 3),
            fmt_opt(tr.lc_usable_ms, 2),
            fmt_opt(tr.ex_delta_settled_pws_mib, 3),
            fmt_opt(tr.ex_delta_settled_pb_mib, 3),
            fmt_opt(tr.ex_delta_peak_pws_mib, 3),
            fmt_opt(tr.ex_delta_peak_pb_mib, 3),
            fmt_opt(tr.ex_usable_ms, 2),
            fmt_opt(tr.paired_delta_settled_pws_mib, 3),
            fmt_opt(tr.paired_delta_settled_pb_mib, 3),
            fmt_opt(tr.paired_delta_peak_pws_mib, 3),
            fmt_opt(tr.paired_delta_peak_pb_mib, 3),
            fmt_opt(tr.paired_delta_usable_ms, 2),
        ));
    }
    fs::write(out_dir.join("explorer_compare.csv"), csv).map_err(|e| e.to_string())?;
    println!(
        "Overall qualification classification: {:?} | Saved {}",
        overall_status,
        json_path.display()
    );

    if own_root {
        let _ = cleanup_fixtures(&root);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_launch_gets_its_own_temporary_settings_file() {
        let a = TestSettings::new().unwrap();
        let b = TestSettings::new().unwrap();
        assert_ne!(a.path(), b.path());
        assert!(a.path().starts_with(std::env::temp_dir()));
        assert!(!a.path().exists(), "a launch must start from defaults");

        let cmd = lc_command(Path::new("lc.exe"), "S", Path::new("m.jsonl"), &a);
        let args: Vec<PathBuf> = cmd.get_args().map(PathBuf::from).collect();
        assert_eq!(
            args,
            [
                PathBuf::from("S"),
                PathBuf::from("--metrics-out"),
                PathBuf::from("m.jsonl"),
                PathBuf::from("--test-settings"),
                a.path(),
            ]
        );

        fs::write(a.path(), "{}").unwrap();
        let (dir_a, dir_b) = (a.dir.clone(), b.dir.clone());
        drop(a);
        assert!(!dir_a.exists());
        assert!(dir_b.exists());
        drop(b);
        assert!(!dir_b.exists());
    }

    #[test]
    fn only_lc_command_launches_the_app() {
        let src = include_str!("main.rs");
        let launch = concat!("Command::new(", "exe)");
        assert_eq!(src.matches(launch).count(), 1);
    }

    #[test]
    fn signed_delta_preserves_negative_values() {
        let neg = signed_delta_mib(10 * 1024 * 1024, 15 * 1024 * 1024);
        assert!((neg - (-5.0)).abs() < 1e-9, "expected -5.0 MiB, got {neg}");

        let pos = signed_delta_mib(18 * 1024 * 1024, 12 * 1024 * 1024);
        assert!((pos - 6.0).abs() < 1e-9, "expected +6.0 MiB, got {pos}");

        let paired_lc_lower = signed_paired_delta(4.5, 68.5);
        assert!((paired_lc_lower - (-64.0)).abs() < 1e-9);

        let paired_lc_higher = signed_paired_delta(72.0, 68.5);
        assert!((paired_lc_higher - 3.5).abs() < 1e-9);
    }

    #[test]
    fn fixture_url_and_path_ownership_matching() {
        let targets = vec![
            PathBuf::from(r"C:\Users\Tester\AppData\Local\Temp\lc-fixtures-1\S"),
            PathBuf::from(r"C:\Users\Tester\AppData\Local\Temp\lc-fixtures-1\my folder\café"),
        ];

        // Exact LocationURL match (case-insensitive, trailing slash, percent-encoded)
        assert!(matches_fixture_target(
            Some("file:///c:/users/tester/appdata/local/temp/lc-fixtures-1/S/"),
            None,
            &targets
        ));
        assert!(matches_fixture_target(
            Some("file:///C:/Users/Tester/AppData/Local/Temp/lc-fixtures-1/my%20folder/caf%C3%A9"),
            None,
            &targets
        ));

        // Extended path prefix via Document.Folder.Self.Path
        assert!(matches_fixture_target(
            None,
            Some(r"\\?\C:\Users\Tester\AppData\Local\Temp\lc-fixtures-1\S"),
            &targets
        ));

        // Reject sibling prefix collisions, child paths, non-file URLs, and unrelated folders
        assert!(!matches_fixture_target(
            Some("file:///C:/Users/Tester/AppData/Local/Temp/lc-fixtures-1/S10"),
            Some(r"C:\Users\Tester\AppData\Local\Temp\lc-fixtures-1\S10"),
            &targets
        ));
        assert!(!matches_fixture_target(
            Some("file:///C:/Users/Tester/AppData/Local/Temp/lc-fixtures-1/S/nested"),
            None,
            &targets
        ));
        assert!(!matches_fixture_target(
            Some("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"),
            Some(r"C:\Users\Tester\Documents"),
            &targets
        ));
        assert!(!matches_fixture_target(None, None, &targets));

        // Verify OWNED_WINDOW stdout validation rejects non-fixture windows and count mismatches
        assert_eq!(
            verify_opened_windows_match_targets(
                "OWNED_WINDOW=file:///C:/Users/Tester/AppData/Local/Temp/lc-fixtures-1/S\t\nOWNED_WINDOW=\tC:\\Users\\Tester\\AppData\\Local\\Temp\\lc-fixtures-1\\my folder\\café\nUSABLE_MS=200.0;OPENED=2;TIMED_OUT=0",
                &targets
            )
            .unwrap(),
            2
        );
        assert!(
            verify_opened_windows_match_targets(
                "OWNED_WINDOW=file:///C:/Users/Tester/Documents\t\nUSABLE_MS=200.0;OPENED=1;TIMED_OUT=0",
                &targets
            )
            .is_err()
        );
    }

    #[test]
    fn invalid_and_missing_samples_are_rejected_never_zero_clamped() {
        // Empty sample slices
        let empty_err = summarize_lc_memory_samples(&[], &[]).unwrap_err();
        assert_eq!(empty_err, "missing valid memory sample");

        // Post-exit / pre-init handle count < 100 must be rejected, never 0-clamped
        let low_handles = [MemSample {
            private_ws_bytes: 32_768,
            private_bytes: 65_536,
            working_set_bytes: 65_536,
            handles: 12,
            gdi: 0,
            user: 0,
        }];
        let err = summarize_lc_memory_samples(&low_handles, &low_handles).unwrap_err();
        assert_eq!(err, "missing valid memory sample");

        // Valid startup sample but no valid settled sample
        let valid_sample = MemSample {
            private_ws_bytes: 4 * 1024 * 1024,
            private_bytes: 8 * 1024 * 1024,
            working_set_bytes: 10 * 1024 * 1024,
            handles: 140,
            gdi: 12,
            user: 10,
        };
        assert_eq!(
            summarize_lc_memory_samples(&[valid_sample], &low_handles).unwrap_err(),
            "missing valid memory sample"
        );

        // Valid startup + settled samples return median settled and max peak
        let valid_s2 = MemSample {
            private_ws_bytes: 6 * 1024 * 1024,
            private_bytes: 10 * 1024 * 1024,
            working_set_bytes: 12 * 1024 * 1024,
            handles: 150,
            gdi: 14,
            user: 12,
        };
        let valid_s3 = MemSample {
            private_ws_bytes: 5 * 1024 * 1024,
            private_bytes: 9 * 1024 * 1024,
            working_set_bytes: 11 * 1024 * 1024,
            handles: 145,
            gdi: 13,
            user: 11,
        };
        let (spws, spb, ppws, ppb) = summarize_lc_memory_samples(
            &[valid_sample, valid_s2, valid_s3],
            &[valid_sample, valid_s2, valid_s3],
        )
        .unwrap();
        assert_eq!(spws, 5 * 1024 * 1024);
        assert_eq!(spb, 9 * 1024 * 1024);
        assert_eq!(ppws, 6 * 1024 * 1024);
        assert_eq!(ppb, 10 * 1024 * 1024);

        // Explorer sample rejection on empty or zero bytes
        assert_eq!(
            summarize_explorer_memory_samples(&[]).unwrap_err(),
            "missing valid memory sample"
        );
        assert_eq!(
            summarize_explorer_memory_samples(&[(0, 1024)]).unwrap_err(),
            "missing valid memory sample"
        );

        // PowerShell launch output validation rejects timeout, mismatch, and missing lines
        assert!(parse_explorer_launch_output("USABLE_MS=120.5;OPENED=0;TIMED_OUT=1", 1).is_err());
        assert!(parse_explorer_launch_output("USABLE_MS=120.5;OPENED=1;TIMED_OUT=0", 10).is_err());
        assert!(parse_explorer_launch_output("USABLE_MS=0.0;OPENED=1;TIMED_OUT=0", 1).is_err());
        assert!(parse_explorer_launch_output("", 1).is_err());
        assert_eq!(
            parse_explorer_launch_output("USABLE_MS=412.35;OPENED=1;TIMED_OUT=0", 1).unwrap(),
            (412.35, 1)
        );
    }

    #[test]
    fn sha256_digest_and_hex_formatting_match_nist_vectors() {
        assert_eq!(
            format_sha256_hex(&sha256_bytes(b"")),
            "E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855"
        );
        assert_eq!(
            format_sha256_hex(&sha256_bytes(b"abc")),
            "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD"
        );
        assert_eq!(
            format_sha256_hex(&sha256_bytes(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248D6A61D20638B8E5C026930C3E6039A33CE45964FF2167F6ECEDD419DB06C1"
        );

        // Verify zero-padded two-digit hex formatting across all 32 bytes
        let mut leading_zero_digest = [0u8; 32];
        leading_zero_digest[0] = 0x00;
        leading_zero_digest[1] = 0x0A;
        leading_zero_digest[31] = 0xFF;
        let hex = format_sha256_hex(&leading_zero_digest);
        assert_eq!(hex.len(), 64);
        assert!(hex.starts_with("000A"));
        assert!(hex.ends_with("FF"));
    }

    #[test]
    fn qualification_classification_follows_spec_criteria() {
        // Clear PASS on S (>25% lower PrivateWS and faster usable navigation)
        let lc_pws = [3.0; 10];
        let lc_ms = [200.0; 10];
        let ex_pws = [70.0; 10];
        let ex_ms = [1500.0; 10];
        let paired_pws: Vec<f64> = lc_pws.iter().zip(&ex_pws).map(|(l, e)| l - e).collect();
        let paired_ms: Vec<f64> = lc_ms.iter().zip(&ex_ms).map(|(l, e)| l - e).collect();
        let (status, _) =
            classify_scenario_comparison("S", 10, 0, &lc_pws, &ex_pws, &paired_pws, &paired_ms);
        assert_eq!(status, QualificationStatus::Pass);

        // FAIL when reduction < 25% on S
        let lc_high = [60.0; 10];
        let paired_high: Vec<f64> = lc_high.iter().zip(&ex_pws).map(|(l, e)| l - e).collect();
        let (status_fail, _) =
            classify_scenario_comparison("S", 10, 0, &lc_high, &ex_pws, &paired_high, &paired_ms);
        assert_eq!(status_fail, QualificationStatus::Fail);

        // INCONCLUSIVE when Explorer reuses memory (non-positive incremental PWS) or paired deltas flip sign
        let mut ex_reused = vec![70.0; 9];
        ex_reused.push(-5.0);
        let paired_reused: Vec<f64> = lc_pws.iter().zip(&ex_reused).map(|(l, e)| l - e).collect();
        let (status_inc, _) = classify_scenario_comparison(
            "S",
            10,
            0,
            &lc_pws,
            &ex_reused,
            &paired_reused,
            &paired_ms,
        );
        assert_eq!(status_inc, QualificationStatus::Inconclusive);
    }
}
