use serde::Serialize;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

static QPC_FREQ: AtomicU64 = AtomicU64::new(0);

fn qpc_freq() -> u64 {
    let f = QPC_FREQ.load(Ordering::Relaxed);
    if f != 0 {
        return f;
    }
    let mut freq = 0i64;
    unsafe {
        let _ = QueryPerformanceFrequency(&mut freq);
    }
    let f = freq.max(1) as u64;
    QPC_FREQ.store(f, Ordering::Relaxed);
    f
}

pub fn qpc_now() -> u64 {
    let mut c = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
    }
    c.max(0) as u64
}

pub fn ticks_to_us(delta_ticks: u64) -> u64 {
    let freq = qpc_freq();
    ((delta_ticks as u128 * 1_000_000) / freq as u128) as u64
}

#[derive(Serialize)]
struct MetricEvent<'a> {
    event: &'a str,
    since_start_us: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    tab_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    nav_gen: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<&'a str>,
}

pub struct MetricsSink {
    start_qpc: u64,
    file: Mutex<std::fs::File>,
    pub cancelled_gen_drops: AtomicU64,
    pub queue_peak: AtomicU64,
}

impl MetricsSink {
    pub fn open(path: PathBuf, start_qpc: u64) -> Result<Self, String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        let f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&path)
            .map_err(|e| format!("Failed to open metrics file: {e}"))?;
        let sink = Self {
            start_qpc,
            file: Mutex::new(f),
            cancelled_gen_drops: AtomicU64::new(0),
            queue_peak: AtomicU64::new(0),
        };
        sink.record("process_start", None, None, None, None);
        Ok(sink)
    }

    pub fn record(
        &self,
        event: &str,
        tab_id: Option<u64>,
        nav_gen: Option<u64>,
        count: Option<usize>,
        detail: Option<&str>,
    ) {
        let now = qpc_now();
        let since_start_us = ticks_to_us(now.saturating_sub(self.start_qpc));
        let ev = MetricEvent {
            event,
            since_start_us,
            tab_id,
            nav_gen,
            count,
            detail,
        };
        if let Ok(line) = serde_json::to_string(&ev)
            && let Ok(mut guard) = self.file.lock()
        {
            let _ = writeln!(guard, "{line}");
            let _ = guard.flush();
        }
    }

    pub fn record_drop(&self) {
        self.cancelled_gen_drops.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_queue_depth(&self, depth: u64) {
        let mut prev = self.queue_peak.load(Ordering::Relaxed);
        while depth > prev {
            match self.queue_peak.compare_exchange_weak(
                prev,
                depth,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => prev = actual,
            }
        }
    }
}
