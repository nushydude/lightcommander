use crate::fs::enum_dir::ReadEvent;
use crate::model::entry::{EntryRecord, FILE_ATTR_DIRECTORY, RawBatch, compute_ext_offset};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub enum FakeMode {
    SlowMs(u64),
    Denied,
    PartialThenFail,
    StaleLate,
}

impl FakeMode {
    pub fn parse(s: &str) -> Option<Self> {
        if let Some(rest) = s.strip_prefix("slow:") {
            rest.parse::<u64>().ok().map(Self::SlowMs)
        } else if s == "denied" {
            Some(Self::Denied)
        } else if s == "partial-fail" {
            Some(Self::PartialThenFail)
        } else if s == "stale-late" {
            Some(Self::StaleLate)
        } else {
            None
        }
    }
}

pub fn run_fake_enumeration(
    tab_id: u64,
    nav_gen: u64,
    mode: &FakeMode,
    cancel: &Arc<AtomicBool>,
    tx: &SyncSender<ReadEvent>,
) {
    match mode {
        FakeMode::SlowMs(ms) => {
            let deadline = Instant::now() + Duration::from_millis(*ms);
            while Instant::now() < deadline {
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            if cancel.load(Ordering::Acquire) {
                return;
            }
            let batch = make_synthetic_batch(5, "slow_item");
            let _ = tx.send(ReadEvent::Batch {
                tab_id,
                nav_gen,
                batch,
            });
            let _ = tx.send(ReadEvent::End {
                tab_id,
                nav_gen,
                total_raw: 5,
            });
        }
        FakeMode::Denied => {
            let _ = tx.send(ReadEvent::Failure {
                tab_id,
                nav_gen,
                title: "Access denied".to_string(),
                detail: "You do not have permission to view this folder.".to_string(),
            });
        }
        FakeMode::PartialThenFail => {
            let batch = make_synthetic_batch(10, "partial_item");
            let _ = tx.send(ReadEvent::Batch {
                tab_id,
                nav_gen,
                batch,
            });
            std::thread::sleep(Duration::from_millis(40));
            let _ = tx.send(ReadEvent::Failure {
                tab_id,
                nav_gen,
                title: "Location unavailable".to_string(),
                detail: "The device or connection became unavailable mid-listing.".to_string(),
            });
        }
        FakeMode::StaleLate => {
            std::thread::sleep(Duration::from_millis(250));
            let batch = make_synthetic_batch(3, "stale_item");
            let _ = tx.send(ReadEvent::Batch {
                tab_id,
                nav_gen,
                batch,
            });
            let _ = tx.send(ReadEvent::End {
                tab_id,
                nav_gen,
                total_raw: 3,
            });
        }
    }
}

fn make_synthetic_batch(count: usize, prefix: &str) -> RawBatch {
    let mut batch = RawBatch {
        name_arena: Vec::new(),
        entries: Vec::new(),
        created_ft: Vec::new(),
        accessed_ft: Vec::new(),
        recycle_meta: None,
    };
    for i in 0..count {
        let is_dir = i == 0;
        let name = if is_dir {
            format!("{prefix}_dir_{i}")
        } else {
            format!("{prefix}_{i}.txt")
        };
        let u: Vec<u16> = name.encode_utf16().collect();
        let off = batch.name_arena.len() as u32;
        batch.name_arena.extend_from_slice(&u);
        let attrs = if is_dir { FILE_ATTR_DIRECTORY } else { 0x80 };
        batch.entries.push(EntryRecord {
            name_offset: off,
            name_len: u.len() as u16,
            ext_offset: compute_ext_offset(&u, is_dir),
            attrs,
            reparse_tag: 0,
            size: if is_dir { 0 } else { (i as u64 + 1) * 512 },
            modified_ft: 134_116_704_000_000_000,
        });
    }
    batch
}
