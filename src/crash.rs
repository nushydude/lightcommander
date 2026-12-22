//! Local crash log. A panic hook records every panic, including the ones that `catch_unwind`
//! later hides, in a small text file next to `settings.json`. Nothing is sent anywhere.
//!
//! The hook must not panic itself (that aborts the process), so nothing here indexes, unwraps or
//! calls code that can. It also must not hang: the log lock is only waited for briefly.

use std::fmt::Write as _;
use std::io::Write as _;
use std::panic::{AssertUnwindSafe, PanicHookInfo, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{GetModuleInformation, MODULEINFO};
use windows::Win32::System::SystemInformation::GetSystemTime;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetCurrentThreadId, GetThreadDescription,
};

/// When the log is larger than this it becomes `crash.log.old`, replacing the previous one.
const MAX_LOG_BYTES: u64 = 256 * 1024;
const MAX_MESSAGE_BYTES: usize = 1024;
/// A panic that repeats is written in full this often, then only as a count at 10, 100, 1000...
const FULL_RECORDS_PER_PLACE: u32 = 3;
const MAX_PLACES: usize = 64;
/// The panicking thread may be the UI thread, so it gives up its record rather than wait longer.
const MAX_LOCK_WAIT: Duration = Duration::from_millis(50);
const MAX_FRAMES: usize = 62;

static LOG: OnceLock<CrashLog> = OnceLock::new();
static MAIN_THREAD_ID: AtomicU32 = AtomicU32::new(0);
static EXE_BASE: AtomicUsize = AtomicUsize::new(0);
static EXE_SIZE: AtomicUsize = AtomicUsize::new(0);

#[link(name = "kernel32")]
unsafe extern "system" {
    fn RtlCaptureStackBackTrace(
        frames_to_skip: u32,
        frames_to_capture: u32,
        back_trace: *mut usize,
        back_trace_hash: *mut u32,
    ) -> u16;
}

/// Where this session may log panics. Test, benchmark and metrics sessions never use the user's
/// real folder: with `--test-settings` they log beside that file, otherwise only to stderr.
/// Decided from the raw arguments, so that a panic while they are parsed is logged too.
pub fn log_path(args: &[String]) -> Option<PathBuf> {
    let test_settings = args
        .iter()
        .rposition(|a| a == "--test-settings")
        .and_then(|i| args.get(i + 1));
    if let Some(settings) = test_settings {
        return Some(PathBuf::from(format!("{settings}.crash.log")));
    }
    if args.iter().any(|a| {
        a.starts_with("--test-") || a.starts_with("--bench-") || a.starts_with("--metrics-")
    }) {
        return None;
    }
    Some(crate::settings::default_settings_path()?.with_file_name("crash.log"))
}

/// Install the panic hook. The previous hook still runs, so stderr output stays the same.
/// Call this once, from the main thread.
pub fn install(path: Option<PathBuf>) {
    unsafe {
        MAIN_THREAD_ID.store(GetCurrentThreadId(), Ordering::Relaxed);
        let mut info = MODULEINFO::default();
        if let Ok(exe) = GetModuleHandleW(None)
            && GetModuleInformation(
                GetCurrentProcess(),
                exe,
                &mut info,
                std::mem::size_of::<MODULEINFO>() as u32,
            )
            .is_ok()
        {
            EXE_BASE.store(info.lpBaseOfDll as usize, Ordering::Relaxed);
            EXE_SIZE.store(info.SizeOfImage as usize, Ordering::Relaxed);
        }
    }
    if let Some(path) = path {
        let _ = LOG.set(CrashLog::new(path));
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        record_panic(info);
        previous(info);
    }));
}

/// Run one task of a thread that must outlive it. Returns `None` if the task panicked; the hook
/// has logged that by then.
pub fn catch<T>(task: impl FnOnce() -> T) -> Option<T> {
    catch_unwind(AssertUnwindSafe(task)).ok()
}

/// Log which window message a caught panic cut short.
pub fn note_abandoned_message(msg: u32) {
    if let Some(log) = LOG.get() {
        log.record(&Event {
            file: "window message",
            line: msg,
            column: 0,
            message: "The window message above was abandoned after a panic.",
            frames: &[],
        });
    }
}

fn record_panic(info: &PanicHookInfo<'_>) {
    let Some(log) = LOG.get() else {
        return;
    };
    let mut frames = [0usize; MAX_FRAMES];
    let count = unsafe {
        RtlCaptureStackBackTrace(
            0,
            MAX_FRAMES as u32,
            frames.as_mut_ptr(),
            std::ptr::null_mut(),
        )
    };
    let (file, line, column) = info
        .location()
        .map_or(("unknown", 0, 0), |l| (l.file(), l.line(), l.column()));
    log.record(&Event {
        file,
        line,
        column,
        message: info.payload_as_str().unwrap_or("(no message)"),
        frames: frames.get(..usize::from(count)).unwrap_or_default(),
    });
}

struct Event<'a> {
    file: &'a str,
    line: u32,
    column: u32,
    message: &'a str,
    frames: &'a [usize],
}

#[derive(Debug, PartialEq, Eq)]
enum Detail {
    Full,
    CountOnly(u32),
    Nothing,
}

/// How often each place in the code has panicked in this session.
#[derive(Default)]
struct Places(Vec<(u64, u32)>);

impl Places {
    fn admit(&mut self, place: u64) -> Detail {
        let count = if let Some((_, count)) = self.0.iter_mut().find(|(p, _)| *p == place) {
            *count = count.saturating_add(1);
            *count
        } else if self.0.len() < MAX_PLACES {
            self.0.push((place, 1));
            1
        } else {
            return Detail::Nothing;
        };
        if count <= FULL_RECORDS_PER_PLACE {
            Detail::Full
        } else if count >= 10 && 10u32.checked_pow(count.ilog10()) == Some(count) {
            Detail::CountOnly(count)
        } else {
            Detail::Nothing
        }
    }
}

struct CrashLog {
    path: PathBuf,
    places: Mutex<Places>,
    /// Records given up because another thread held the lock too long.
    missed: AtomicU32,
}

impl CrashLog {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            places: Mutex::new(Places::default()),
            missed: AtomicU32::new(0),
        }
    }

    fn lock_briefly(&self) -> Option<MutexGuard<'_, Places>> {
        let begun = Instant::now();
        loop {
            match self.places.try_lock() {
                Ok(guard) => return Some(guard),
                Err(TryLockError::Poisoned(e)) => return Some(e.into_inner()),
                Err(TryLockError::WouldBlock) if begun.elapsed() >= MAX_LOCK_WAIT => return None,
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(1)),
            }
        }
    }

    fn record(&self, event: &Event<'_>) {
        // Held while writing, so that records do not mix and only one thread rotates the file.
        let Some(mut places) = self.lock_briefly() else {
            self.missed.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let text = match places.admit(place_id(event)) {
            Detail::Full => {
                let missed = self.missed.swap(0, Ordering::Relaxed);
                format_record(event, missed)
            }
            Detail::CountOnly(count) => format!(
                "{} pid {} {}:{}:{} has now happened {count} times\r\n\r\n",
                timestamp(),
                std::process::id(),
                event.file,
                event.line,
                event.column
            ),
            Detail::Nothing => return,
        };
        append(&self.path, &text);
    }
}

fn place_id(event: &Event<'_>) -> u64 {
    // FNV-1a
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let numbers = (u64::from(event.line) << 32) | u64::from(event.column);
    for byte in event.file.bytes().chain(numbers.to_le_bytes()) {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn append(path: &Path, text: &str) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_LOG_BYTES) {
        let mut old = path.as_os_str().to_os_string();
        old.push(".old");
        if std::fs::rename(path, &old).is_err() {
            return; // Never grow past the cap.
        }
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = file.write_all(text.as_bytes());
    }
}

fn timestamp() -> String {
    let t = unsafe { GetSystemTime() };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

/// `std::thread::current()` can panic while a thread is ending, so ask Windows instead. Rust
/// passes every thread name on to it.
fn thread_label() -> String {
    let id = unsafe { GetCurrentThreadId() };
    if id == MAIN_THREAD_ID.load(Ordering::Relaxed) {
        return "main".to_string();
    }
    let mut name = String::new();
    unsafe {
        if let Ok(raw) = GetThreadDescription(GetCurrentThread()) {
            if !raw.is_null() {
                name = String::from_utf16_lossy(raw.as_wide());
            }
            let _ = LocalFree(Some(HLOCAL(raw.0.cast())));
        }
    }
    if name.is_empty() {
        format!("unnamed ({id})")
    } else {
        name
    }
}

fn format_record(event: &Event<'_>, missed: u32) -> String {
    let mut out = String::with_capacity(4096);
    let end = event.message.floor_char_boundary(MAX_MESSAGE_BYTES);
    let message = event.message.get(..end).unwrap_or_default();
    let _ = write!(
        out,
        "{} LightCommander {} pid {}\r\nthread: {}\r\nat: {}:{}:{}\r\nmessage: {}\r\n",
        timestamp(),
        env!("CARGO_PKG_VERSION"),
        std::process::id(),
        thread_label(),
        event.file,
        event.line,
        event.column,
        message.replace(['\r', '\n'], " "),
    );
    if missed > 0 {
        let _ = write!(out, "not recorded before this: {missed}\r\n");
    }
    if !event.frames.is_empty() {
        // Release builds have no symbols. An offset into the exe can be looked up in the linker
        // map that the release workflow keeps for each version; other addresses are in system DLLs.
        let base = EXE_BASE.load(Ordering::Relaxed);
        let size = EXE_SIZE.load(Ordering::Relaxed);
        let _ = write!(out, "stack (exe at {base:#x}, exe+offset):");
        for &frame in event.frames {
            let _ = match frame.checked_sub(base) {
                Some(offset) if offset < size => write!(out, " exe+{offset:#x}"),
                _ => write!(out, " {frame:#x}"),
            };
        }
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lc-crash-{tag}-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    fn event(line: u32, message: &str) -> Event<'_> {
        Event {
            file: "src\\x.rs",
            line,
            column: 7,
            message,
            frames: &[0x10],
        }
    }

    #[test]
    fn test_and_bench_sessions_never_log_to_the_real_folder() {
        let path = |args: &[&str]| {
            log_path(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
                .map(|p| p.to_string_lossy().into_owned())
        };
        let real = path(&[]).unwrap();
        assert!(
            real.ends_with(r"\LightCommander\crash.log"),
            "unexpected {real}"
        );
        assert_eq!(path(&[r"C:\Data"]), Some(real));
        assert_eq!(
            path(&["--bench-action", "quit", "--test-settings", r"D:\t\s.json"]).unwrap(),
            r"D:\t\s.json.crash.log"
        );
        for flag in [
            "--metrics-out",
            "--test-theme",
            "--test-size",
            "--test-entry-cap",
            "--test-mem-cap",
            "--test-fake-dir",
            "--bench-action",
            "--bench-actions-file",
            "--bench-exit-after-settled-ms",
        ] {
            assert_eq!(path(&[r"C:\Data", flag, "1"]), None, "{flag}");
        }
        assert_eq!(path(&["--test-settings"]), None);
    }

    #[test]
    fn records_say_what_happened_and_where() {
        let dir = temp_dir("record");
        let log = CrashLog::new(dir.join("new").join("crash.log"));
        let long = format!("first\nsecond {}", "é".repeat(5000));
        std::thread::Builder::new()
            .name("lc-some-worker".into())
            .spawn(move || {
                log.record(&event(12, &long));
                log
            })
            .unwrap()
            .join()
            .unwrap();
        let text = std::fs::read_to_string(dir.join("new").join("crash.log")).unwrap();
        assert!(text.contains(concat!("LightCommander ", env!("CARGO_PKG_VERSION"))));
        assert!(text.contains("thread: lc-some-worker\r\n"));
        assert!(text.contains("at: src\\x.rs:12:7\r\n"));
        assert!(text.contains("message: first second éé"));
        assert!(text.contains(" 0x10\r\n"));
        assert!(text.len() < 2048, "{} bytes", text.len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_repeating_panic_writes_little() {
        let dir = temp_dir("repeat");
        let path = dir.join("crash.log");
        let log = CrashLog::new(path.clone());
        for _ in 0..1000 {
            log.record(&event(1, "again"));
        }
        for line in 0..1000 {
            log.record(&event(line, "many places"));
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches("message: again").count(), 3);
        for count in ["10", "100", "1000"] {
            assert!(text.contains(&format!("happened {count} times")), "{count}");
        }
        assert_eq!(text.matches("message: many places").count(), MAX_PLACES - 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_log_is_rotated_at_the_cap() {
        let dir = temp_dir("rotate");
        let path = dir.join("crash.log");
        std::fs::write(dir.join("crash.log.old"), b"older").unwrap();
        std::fs::write(&path, vec![b'x'; MAX_LOG_BYTES as usize + 1]).unwrap();
        CrashLog::new(path.clone()).record(&event(1, "fresh"));
        assert!(std::fs::metadata(&path).unwrap().len() < 1024);
        assert_eq!(
            std::fs::metadata(dir.join("crash.log.old")).unwrap().len(),
            MAX_LOG_BYTES + 1
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn panics_on_many_threads_are_all_recorded_whole() {
        let dir = temp_dir("threads");
        let path = dir.join("crash.log");
        let log = CrashLog::new(path.clone());
        let start = std::sync::Barrier::new(8);
        std::thread::scope(|s| {
            for line in 0..8 {
                let (log, start) = (&log, &start);
                s.spawn(move || {
                    start.wait();
                    log.record(&event(line, "at once"));
                });
            }
        });
        let text = std::fs::read_to_string(&path).unwrap();
        let written = text.matches("message: at once\r\nstack").count();
        assert_eq!(written + log.missed.load(Ordering::Relaxed) as usize, 8);
        assert!(written >= 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stuck_log_does_not_hang_the_panicking_thread() {
        let dir = temp_dir("stuck");
        let log = CrashLog::new(dir.join("crash.log"));
        let held = log.places.lock().unwrap();
        let begun = Instant::now();
        std::thread::scope(|s| {
            s.spawn(|| log.record(&event(1, "lost")));
        });
        assert!(begun.elapsed() < Duration::from_secs(5));
        drop(held);
        log.record(&event(2, "kept"));
        let text = std::fs::read_to_string(dir.join("crash.log")).unwrap();
        assert!(!text.contains("lost"));
        assert!(text.contains("not recorded before this: 1\r\n"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn catch_reports_a_panic_as_none() {
        assert_eq!(catch(|| 5), Some(5));
        assert_eq!(catch(|| -> i32 { panic!("test panic") }), None);
    }
}
