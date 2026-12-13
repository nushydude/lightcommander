use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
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
        other => {
            eprintln!("Unknown command: {other}");
            std::process::exit(2);
        }
    }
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
    let mut cmd = Command::new(exe);
    cmd.arg(root.join("S"))
        .arg("--metrics-out")
        .arg(&metrics_file);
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
    let t0 = Instant::now();
    let mut child = Command::new(exe)
        .arg(dir)
        .arg("--metrics-out")
        .arg(metrics_file)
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
    let mut child = Command::new(exe)
        .arg(dir)
        .arg("--metrics-out")
        .arg(metrics_file)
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

    let mut cmd = Command::new(exe);
    cmd.arg(&s1)
        .arg("--metrics-out")
        .arg(&mfile)
        .arg("--bench-action")
        .arg("wait_settled");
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
            } else if ev.event == "first_page_painted" && gen_id >= 2 {
                if let Some(st) = nav_starts.get(&(tid, gen_id)) {
                    deltas.push(ev.since_start_us.saturating_sub(*st) as f64 / 1000.0);
                }
            }
        }
    }
    Ok(deltas)
}

fn run_l_filter_bench(exe: &Path, root: &Path) -> Result<Vec<f64>, String> {
    let mfile = root.join("l_filter_metrics.jsonl");
    let _ = fs::remove_file(&mfile);
    let l_dir = root.join("L");
    let mut cmd = Command::new(exe);
    cmd.arg(&l_dir)
        .arg("--metrics-out")
        .arg(&mfile)
        .arg("--bench-action")
        .arg("wait_settled");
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
        } else if ev.event == "final_sorted_paint" {
            if let Some(fs_us) = last_filter_start.take() {
                deltas.push(ev.since_start_us.saturating_sub(fs_us) as f64 / 1000.0);
            }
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
    let mut child = Command::new(exe)
        .arg(&l_dir)
        .arg("--metrics-out")
        .arg(&mfile)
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
        let mut child = Command::new(exe)
            .arg(r"C:\lc-fake-slow-path")
            .arg("--test-fake-dir")
            .arg("slow:15000")
            .arg("--metrics-out")
            .arg(&mfile)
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
    let mut cmd = Command::new(exe);
    cmd.arg(root.join("S")).arg("--metrics-out").arg(&mfile);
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
            if let Some(oa) = all_opened_at {
                if oa.elapsed() >= Duration::from_secs(5) {
                    settled_pws_samples.push(s.private_ws_bytes);
                }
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
    let mut child = Command::new(exe)
        .arg(root.join("S"))
        .arg("--metrics-out")
        .arg(&mfile)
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

    let mut cmd = Command::new(exe);
    cmd.arg(&s_dir)
        .arg("--metrics-out")
        .arg(&mfile)
        .arg("--bench-action")
        .arg("wait_settled");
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
                } else if ev.event == "first_page_painted" {
                    if let Some(st) = nav_starts.get(&(tid, gen_id)) {
                        deltas.push(ev.since_start_us.saturating_sub(*st) as f64 / 1000.0);
                    }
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

    let mut cmd = Command::new(exe);
    cmd.arg(&s1)
        .arg("--metrics-out")
        .arg(&mfile)
        .arg("--bench-actions-file")
        .arg(&afile);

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

    let report = FullBenchReport {
        exe: exe.display().to_string(),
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

#[derive(Serialize)]
struct ExplorerTrial {
    scenario: String,
    trial: usize,
    lc_delta_pws_mib: f64,
    lc_delta_pb_mib: f64,
    lc_usable_ms: f64,
    ex_delta_pws_mib: f64,
    ex_delta_pb_mib: f64,
    ex_usable_ms: f64,
}

#[derive(Serialize)]
struct ExplorerCompareReport {
    trials: Vec<ExplorerTrial>,
    summary: Vec<String>,
}

fn sum_explorer_memory() -> (u64, u64) {
    let mut total_pws = 0u64;
    let mut total_pb = 0u64;
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return (0, 0);
        };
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
                if name.eq_ignore_ascii_case("explorer.exe") {
                    if let Ok(hp) = OpenProcess(
                        PROCESS_QUERY_INFORMATION | PROCESS_VM_READ,
                        false,
                        pe.th32ProcessID,
                    ) {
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
                        }
                        let _ = CloseHandle(hp);
                    }
                }
                if Process32NextW(snap, &mut pe).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    (total_pws, total_pb)
}

fn list_explorer_window_hwnds() -> Vec<i64> {
    let out = Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            "(New-Object -ComObject Shell.Application).Windows() | ForEach-Object { $_.HWND }",
        ])
        .output();
    let Ok(out) = out else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.trim().parse::<i64>().ok())
        .collect()
}

fn run_explorer_trial(paths: &[PathBuf]) -> Result<(f64, f64, f64), String> {
    let baseline_hwnds = list_explorer_window_hwnds();
    let (base_pws, base_pb) = sum_explorer_memory();

    let paths_arg = paths
        .iter()
        .map(|p| format!("'{}'", p.display().to_string().replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(",");
    let baseline_ps = baseline_hwnds
        .iter()
        .map(|h| h.to_string())
        .collect::<Vec<_>>()
        .join(",");

    let script = format!(
        r#"
$base = @({baseline_ps})
$targets = @({paths_arg})
$shell = New-Object -ComObject Shell.Application
$sw = [System.Diagnostics.Stopwatch]::StartNew()
foreach ($t in $targets) {{
    Start-Process explorer.exe -ArgumentList "`"$t`""
}}
$newWin = $null
$deadline = (Get-Date).AddSeconds(20)
$openedCount = 0
while ((Get-Date) -lt $deadline) {{
    $wins = @($shell.Windows() | Where-Object {{ $base -notcontains [int64]$_.HWND }})
    if ($wins.Count -ge $targets.Count) {{
        $ready = $true
        foreach ($w in $wins) {{
            try {{
                if ($w.Busy) {{ $ready = $false; break }}
            }} catch {{ $ready = $false; break }}
        }}
        if ($ready) {{
            $openedCount = $wins.Count
            break
        }}
    }}
    Start-Sleep -Milliseconds 25
}}
$sw.Stop()
Write-Output ("USABLE_MS=" + [math]::Round($sw.Elapsed.TotalMilliseconds, 2) + ";OPENED=" + $openedCount)
Start-Sleep -Milliseconds 1500
"#
    );

    let out = Command::new("powershell")
        .args(["-NoProfile", "-Command", &script])
        .output()
        .map_err(|e| e.to_string())?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let usable_ms = stdout
        .lines()
        .find_map(|l| {
            l.strip_prefix("USABLE_MS=")
                .and_then(|rest| rest.split(';').next())
                .and_then(|n| n.parse::<f64>().ok())
        })
        .unwrap_or(0.0);

    let (peak_pws, peak_pb) = sum_explorer_memory();

    // Safely close ONLY windows opened during this trial; never touch pre-existing Explorer windows!
    let cleanup_script = format!(
        r#"
$base = @({baseline_ps})
$shell = New-Object -ComObject Shell.Application
foreach ($w in @($shell.Windows())) {{
    if ($base -notcontains [int64]$w.HWND) {{
        try {{ $w.Quit() }} catch {{}}
    }}
}}
Start-Sleep -Milliseconds 800
"#
    );
    let _ = Command::new("powershell")
        .args(["-NoProfile", "-Command", &cleanup_script])
        .output();

    let delta_pws = peak_pws.saturating_sub(base_pws) as f64 / (1024.0 * 1024.0);
    let delta_pb = peak_pb.saturating_sub(base_pb) as f64 / (1024.0 * 1024.0);
    Ok((delta_pws, delta_pb, usable_ms))
}

fn run_lc_paired_trial(
    exe: &Path,
    root: &Path,
    paths: &[PathBuf],
) -> Result<(f64, f64, f64), String> {
    let mfile = root.join("paired_lc.jsonl");
    let _ = fs::remove_file(&mfile);
    let mut cmd = Command::new(exe);
    cmd.arg(&paths[0]).arg("--metrics-out").arg(&mfile);
    for p in paths.iter().skip(1) {
        cmd.arg("--bench-action")
            .arg(format!("newtab:{}", p.display()))
            .arg("--bench-action")
            .arg("wait_settled");
    }
    cmd.arg("--bench-exit-after-settled-ms").arg("2000");

    let t0 = Instant::now();
    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;

    let mut settled_pws = 0u64;
    let mut settled_pb = 0u64;
    let mut usable_ms = 0.0;
    let expected_tab = paths.len() as u64;

    loop {
        if let Some(s) = sample_child_memory(&child)
            && s.handles >= 100
        {
            settled_pws = s.private_ws_bytes;
            settled_pb = s.private_bytes;
        }
        if usable_ms == 0.0
            && let Ok(events) = parse_metrics_file(&mfile)
        {
            if let Some(ev) = events
                .iter()
                .find(|e| e.event == "first_page_painted" && e.tab_id == Some(expected_tab))
            {
                usable_ms = ev.since_start_us as f64 / 1000.0;
            }
        }
        if let Ok(Some(st)) = child.try_wait() {
            if !st.success() {
                return Err(format!("lc paired trial exited {st}"));
            }
            break;
        }
        if t0.elapsed() > Duration::from_secs(20) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("lc paired trial timed out".to_string());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = fs::remove_file(&mfile);
    Ok((to_mib(settled_pws), to_mib(settled_pb), usable_ms))
}

fn median_of(vals: &[f64]) -> f64 {
    let mut v = vals.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    if v.is_empty() { 0.0 } else { v[v.len() / 2] }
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
    let mut summary = Vec::new();

    for (name, paths) in scenarios {
        let mut lc_pws_list = Vec::new();
        let mut ex_pws_list = Vec::new();
        let mut lc_pb_list = Vec::new();
        let mut ex_pb_list = Vec::new();
        let mut lc_ms_list = Vec::new();
        let mut ex_ms_list = Vec::new();

        for t in 1..=10 {
            let (lc_pws, lc_pb, lc_ms, ex_pws, ex_pb, ex_ms) = if t % 2 == 1 {
                let lc = run_lc_paired_trial(exe, &root, &paths)?;
                let ex = run_explorer_trial(&paths)?;
                (lc.0, lc.1, lc.2, ex.0, ex.1, ex.2)
            } else {
                let ex = run_explorer_trial(&paths)?;
                let lc = run_lc_paired_trial(exe, &root, &paths)?;
                (lc.0, lc.1, lc.2, ex.0, ex.1, ex.2)
            };
            lc_pws_list.push(lc_pws);
            lc_pb_list.push(lc_pb);
            lc_ms_list.push(lc_ms);
            ex_pws_list.push(ex_pws);
            ex_pb_list.push(ex_pb);
            ex_ms_list.push(ex_ms);
            trials.push(ExplorerTrial {
                scenario: name.to_string(),
                trial: t,
                lc_delta_pws_mib: lc_pws,
                lc_delta_pb_mib: lc_pb,
                lc_usable_ms: lc_ms,
                ex_delta_pws_mib: ex_pws,
                ex_delta_pb_mib: ex_pb,
                ex_usable_ms: ex_ms,
            });
        }

        let lc_med_pws = median_of(&lc_pws_list);
        let ex_med_pws = median_of(&ex_pws_list);
        let pct_lower = if ex_med_pws > 0.001 {
            ((ex_med_pws - lc_med_pws) / ex_med_pws) * 100.0
        } else {
            0.0
        };
        let line = format!(
            "{name}: LC median PrivateWS={lc_med_pws:.2} MiB (PrivateBytes={:.2} MiB, usable={:.1} ms) vs Explorer incremental PrivateWS={ex_med_pws:.2} MiB (PrivateBytes={:.2} MiB, usable={:.1} ms) | PrivateWS delta={pct_lower:+.1}%",
            median_of(&lc_pb_list),
            median_of(&lc_ms_list),
            median_of(&ex_pb_list),
            median_of(&ex_ms_list),
        );
        println!("{line}");
        summary.push(line);
    }

    let report = ExplorerCompareReport { trials, summary };
    let json = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
    let json_path = out_dir.join("explorer_compare.json");
    fs::write(&json_path, &json).map_err(|e| e.to_string())?;

    let mut csv = String::from(
        "scenario,trial,lc_delta_pws_mib,lc_delta_pb_mib,lc_usable_ms,ex_delta_pws_mib,ex_delta_pb_mib,ex_usable_ms\n",
    );
    for tr in &report.trials {
        csv.push_str(&format!(
            "{},{},{:.3},{:.3},{:.2},{:.3},{:.3},{:.2}\n",
            tr.scenario,
            tr.trial,
            tr.lc_delta_pws_mib,
            tr.lc_delta_pb_mib,
            tr.lc_usable_ms,
            tr.ex_delta_pws_mib,
            tr.ex_delta_pb_mib,
            tr.ex_usable_ms,
        ));
    }
    fs::write(out_dir.join("explorer_compare.csv"), csv).map_err(|e| e.to_string())?;
    println!("Saved {}", json_path.display());

    if own_root {
        let _ = cleanup_fixtures(&root);
    }
    Ok(())
}
