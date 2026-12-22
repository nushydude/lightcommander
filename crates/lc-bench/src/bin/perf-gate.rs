//! Windowless performance gate for CI: sort, filter and folder enumeration.
//!
//! Compiles the application's own source files, so it measures the shipped code without a window
//! and without any benchmark code in the application.
//!
//! Every time is compared with a plain reference job measured in the same run, because CI machines
//! differ in speed and are often busy. The limits are about 2.5 to 4 times the usual ratio: a slow
//! machine does not fail, a change that makes the code several times slower does.

use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use fs::enum_dir::{ReadEvent, enumerate_directory_with_sink};
use model::entry::{DirSnapshot, EntryRecord, RawBatch, StorageLimits, compute_ext_offset};
use model::filter::{CompiledQuery, filter_sorted_indices_query};
use model::location::WidePath;
use model::sort::{SortColumn, SortDirection, SortSpec, sort_indices};

#[allow(dead_code)]
#[path = "../../../../src/model/entry.rs"]
mod entry;
#[allow(dead_code)]
#[path = "../../../../src/fs/enum_dir.rs"]
mod enum_dir;
#[allow(dead_code)]
#[path = "../../../../src/model/filter.rs"]
mod filter;
#[allow(dead_code)]
#[path = "../../../../src/model/location.rs"]
mod location;
#[allow(dead_code)]
#[path = "../../../../src/metrics.rs"]
mod metrics;
#[allow(dead_code)]
#[path = "../../../../src/model/sort.rs"]
mod sort;

/// The paths under which the application's files refer to each other.
mod model {
    pub(crate) use crate::{entry, filter, location, sort};
}
mod fs {
    pub(crate) use crate::enum_dir;

    /// `location.rs` names these for paths inside archives, which are not measured here.
    pub(crate) mod archive {
        pub(crate) fn normalize_inner_dir(_: &str) -> String {
            unreachable!("no archive paths in this benchmark")
        }
        pub(crate) fn parent_inner_dir(_: &str) -> Option<String> {
            unreachable!("no archive paths in this benchmark")
        }
    }
}

const NAMES: usize = 100_000;
/// Creating files is slow on CI, so the folder on disk is smaller.
const FILES: usize = 10_000;

// Highest accepted ratio to the reference. The usual ratio on a 32-thread desktop, idle and with 24
// busy processes beside it, is given behind each limit.

/// Sorting with `StrCmpLogicalW` for every comparison, as before BL-057, gives 14.
const LIMIT_SORT_NAME: f64 = 10.0; // 2.8 to 4.4
const LIMIT_SORT_SIZE: f64 = 7.0; // 2.3 to 3.1
const LIMIT_FILTER_TEXT: f64 = 3.0; // 0.5 to 0.8
const LIMIT_FILTER_REGEX: f64 = 18.0; // 3.6 to 5.5
const LIMIT_LIST_FOLDER: f64 = 5.0; // 1.1 to 1.4

/// Rounds that are always measured. The best one counts, which removes most of the noise.
const MIN_ROUNDS: usize = 7;
/// A case over its limit is measured up to this often, so that a short busy spell cannot fail it.
const MAX_ROUNDS: usize = 40;

fn main() {
    let root = std::env::temp_dir().join(format!("lc-perf-gate-{}", std::process::id()));
    // Not create_dir_all: an existing folder is not ours to delete.
    if let Err(e) = std::fs::create_dir(&root) {
        eprintln!("perf-gate failed: create {}: {e}", root.display());
        std::process::exit(1);
    }
    let result = run(&root);
    let _ = std::fs::remove_dir_all(&root);
    match result {
        Ok(true) => println!("Performance gate passed."),
        Ok(false) => {
            eprintln!("Performance gate failed: the cases marked SLOW exceed their limit.");
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("perf-gate failed: {e}");
            std::process::exit(1);
        }
    }
}

fn run(root: &Path) -> Result<bool, String> {
    let snap = names_snapshot();
    let shuffled = shuffled_indices(snap.len());
    let names: Vec<Vec<u16>> = (0..snap.len())
        .map(|i| snap.name_slice(i).to_vec())
        .collect();
    // Reference for processor work: order the same names by their raw UTF-16 units.
    let mut plain_sort = || {
        let mut order = shuffled.clone();
        order.sort_unstable_by(|&a, &b| names[a as usize].cmp(&names[b as usize]));
        order.len()
    };
    let sort_by = |column| {
        let (snap, shuffled) = (&snap, &shuffled);
        move || {
            let mut order = shuffled.clone();
            let direction = SortDirection::Ascending;
            sort_indices(snap, &mut order, SortSpec { column, direction });
            order.len()
        }
    };
    let filter_by = |pattern: &str, regex| -> Result<_, String> {
        let query = CompiledQuery::compile(pattern, regex)?;
        let (snap, shuffled) = (&snap, &shuffled);
        Ok(move || filter_sorted_indices_query(snap, shuffled, &query).len())
    };

    println!("case                          time ms  reference ms   ratio   limit");
    let mut ok = true;
    let all = NAMES;
    ok &= gate(
        "sort by name",
        LIMIT_SORT_NAME,
        all,
        &mut plain_sort,
        sort_by(SortColumn::Name),
    )?;
    ok &= gate(
        "sort by size",
        LIMIT_SORT_SIZE,
        all,
        &mut plain_sort,
        sort_by(SortColumn::Size),
    )?;
    let text = filter_by("item_77", false)?;
    let matches = names
        .iter()
        .filter(|n| String::from_utf16_lossy(n).contains("item_77"))
        .count();
    ok &= gate(
        "filter by text",
        LIMIT_FILTER_TEXT,
        matches,
        &mut plain_sort,
        text,
    )?;
    let regex = filter_by(r"_\d*77_.*\.rs$", true)?;
    let matches = regex();
    if matches == 0 || matches == NAMES {
        return Err(format!(
            "the regex filter matched {matches} of {NAMES} names"
        ));
    }
    ok &= gate(
        "filter by regex",
        LIMIT_FILTER_REGEX,
        matches,
        &mut plain_sort,
        regex,
    )?;

    let folder = create_files(root)?;
    let list = || read_folder(&folder);
    ok &= gate(
        "list folder",
        LIMIT_LIST_FOLDER,
        FILES,
        || plain_listing(&folder),
        list,
    )?;
    Ok(ok)
}

/// Compares the best time of `case` with the best time of `reference`. Both return a count that
/// keeps the work from being optimized away; for `case` it must be `expected`.
fn gate(
    label: &str,
    limit: f64,
    expected: usize,
    mut reference: impl FnMut() -> usize,
    case: impl Fn() -> usize,
) -> Result<bool, String> {
    let (mut best_ref, mut best) = (Duration::MAX, Duration::MAX);
    let mut ratio = f64::MAX;
    let mut round = 0;
    while round < MIN_ROUNDS || (ratio > limit && round < MAX_ROUNDS) {
        best_ref = best_ref.min(timed(&mut reference).0);
        let (time, count) = timed(&case);
        if count != expected {
            return Err(format!("{label}: expected {expected} entries, got {count}"));
        }
        best = best.min(time);
        ratio = best.as_secs_f64() / best_ref.as_secs_f64();
        round += 1;
    }
    let ok = ratio <= limit;
    println!(
        "{label:<28} {:>8.2}  {:>12.2}  {ratio:>6.2}  {limit:>6.2}  {}",
        best.as_secs_f64() * 1000.0,
        best_ref.as_secs_f64() * 1000.0,
        if ok { "ok" } else { "SLOW" }
    );
    Ok(ok)
}

fn timed(mut work: impl FnMut() -> usize) -> (Duration, usize) {
    let start = Instant::now();
    let count = black_box(work());
    (start.elapsed(), count)
}

/// File names like those of the lc-bench fixtures: numbers, dots and a few accented letters.
fn file_name(i: usize) -> String {
    let ext = ["txt", "md", "json", "csv", "log", "rs", "png", "bin"][i % 8];
    let accent = if i.is_multiple_of(50) { "_éñ" } else { "" };
    format!("item_{}_{i}{accent}_sample.{ext}", (i * 7) % 10_000)
}

fn names_snapshot() -> DirSnapshot {
    let mut batch = RawBatch {
        name_arena: Vec::new(),
        entries: Vec::with_capacity(NAMES),
        created_ft: Vec::new(),
        accessed_ft: Vec::new(),
        recycle_meta: None,
    };
    for i in 0..NAMES {
        let name: Vec<u16> = file_name(i).encode_utf16().collect();
        batch.entries.push(EntryRecord {
            name_offset: batch.name_arena.len() as u32,
            name_len: name.len() as u16,
            ext_offset: compute_ext_offset(&name, false),
            attrs: 0x20,
            reparse_tag: 0,
            // Few different sizes, so that ties are ordered by name.
            size: (i % 100) as u64,
            modified_ft: 0,
        });
        batch.name_arena.extend_from_slice(&name);
    }
    let mut snap = DirSnapshot::new(Arc::new(WidePath::from_str_lossless(r"C:\bench")));
    snap.append_batch(&batch, StorageLimits::default())
        .expect("the benchmark names fit in the default limits");
    snap
}

/// A fixed shuffle, so that every run sorts the same input.
fn shuffled_indices(len: usize) -> Vec<u32> {
    let mut indices: Vec<u32> = (0..len as u32).collect();
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    for i in (1..len).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        indices.swap(i, (seed % (i as u64 + 1)) as usize);
    }
    indices
}

fn create_files(root: &Path) -> Result<PathBuf, String> {
    let folder = root.join("files");
    std::fs::create_dir(&folder).map_err(|e| e.to_string())?;
    for i in 0..FILES {
        std::fs::write(folder.join(file_name(i)), b"").map_err(|e| e.to_string())?;
    }
    Ok(folder)
}

/// Lists a folder the way the application does.
fn read_folder(folder: &Path) -> usize {
    let dir = Arc::new(WidePath::from_os_str(folder.as_os_str()));
    let mut snap = DirSnapshot::new(Arc::clone(&dir));
    let mut complete = false;
    let cancel = Arc::new(AtomicBool::new(false));
    enumerate_directory_with_sink(1, 1, &dir, &cancel, &mut |event| {
        match event {
            ReadEvent::Batch { batch, .. } => {
                return snap.append_batch(&batch, StorageLimits::default()).is_ok();
            }
            ReadEvent::End { .. } => complete = true,
            ReadEvent::Failure { .. } => {}
        }
        true
    });
    if complete { snap.len() } else { 0 }
}

/// Reference for file system work: the same folder through the standard library.
fn plain_listing(folder: &Path) -> usize {
    std::fs::read_dir(folder).map_or(0, |entries| {
        entries
            .flatten()
            .filter(|entry| entry.metadata().is_ok_and(|m| m.is_file()))
            .count()
    })
}
