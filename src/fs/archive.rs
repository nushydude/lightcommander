use crate::model::entry::{EntryRecord, FILE_ATTR_DIRECTORY, RawBatch, compute_ext_offset};
use crate::model::location::WidePath;
use crate::shell::ops_sta::{ItemOutcome, ItemStatus};
use crate::shell::transfer::{ConflictResolution, TransferControl, TransferPhase};
use sevenz_rust2::{Archive, ArchiveEntry, ArchiveReader, ArchiveWriter, Password};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{FILETIME, HWND, SYSTEMTIME};
use windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime,
};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime as ZipDateTime, ZipArchive, ZipWriter};

const FILE_ATTR_ARCHIVE: u32 = 0x20;
const IO_CHUNK_BYTES: usize = 256 * 1024;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(30);
const WIN_TICKS_PER_SEC: u64 = 10_000_000;
const EPOCH_DIFF_SECS: u64 = 11_644_473_600;
const PREVIEW_TEMP_SUBDIR: &str = "LightCommander-ArchivePreview";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    SevenZ,
}

impl ArchiveFormat {
    pub fn extension(self) -> &'static str {
        match self {
            ArchiveFormat::Zip => ".zip",
            ArchiveFormat::SevenZ => ".7z",
        }
    }
}

pub fn is_archive_path(path: &WidePath) -> Option<ArchiveFormat> {
    let s = path.to_string_lossy();
    let lower = s.trim_end_matches(['\\', '/']).to_ascii_lowercase();
    if lower.ends_with(".zip") {
        Some(ArchiveFormat::Zip)
    } else if lower.ends_with(".7z") {
        Some(ArchiveFormat::SevenZ)
    } else {
        None
    }
}

pub fn normalize_inner_dir(raw: &str) -> String {
    let parts: Vec<&str> = raw
        .split(['/', '\\'])
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    parts.join("/")
}

pub fn join_inner_path(inner_dir: &str, child: &str) -> String {
    let base = normalize_inner_dir(inner_dir);
    let leaf = normalize_inner_dir(child);
    if base.is_empty() {
        leaf
    } else if leaf.is_empty() {
        base
    } else {
        format!("{base}/{leaf}")
    }
}

pub fn parent_inner_dir(inner_dir: &str) -> Option<String> {
    let norm = normalize_inner_dir(inner_dir);
    if norm.is_empty() {
        return None;
    }
    match norm.rfind('/') {
        Some(idx) => Some(norm[..idx].to_string()),
        None => Some(String::new()),
    }
}

/// Validates an archive member path against Zip-Slip traversal, drive prefixes,
/// absolute roots, control characters, and reserved Windows device filenames.
pub fn sanitize_archive_member_path(raw: &str) -> Option<Vec<String>> {
    if raw.is_empty() || raw.contains('\0') {
        return None;
    }
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') {
        return None;
    }
    let trimmed = normalized.trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }

    let mut out = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return None;
        }
        if seg.contains(':') || seg.bytes().any(|b| b < 0x20) {
            return None;
        }
        if is_windows_reserved_name(seg) {
            return None;
        }
        out.push(seg.to_string());
    }
    if out.is_empty() { None } else { Some(out) }
}

fn is_windows_reserved_name(seg: &str) -> bool {
    let cleaned = seg.trim_end_matches([' ', '.']);
    let stem = cleaned.split('.').next().unwrap_or("").to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub fn unique_archive_destination(
    sources: &[WidePath],
    parent_dir: &WidePath,
    format: ArchiveFormat,
) -> WidePath {
    let base_stem = if sources.len() == 1 {
        let p = sources[0].to_os_string();
        let pb = PathBuf::from(&p);
        let is_dir = fs::symlink_metadata(&pb).is_ok_and(|m| m.is_dir());
        let raw_name = if is_dir {
            sources[0].display_name()
        } else {
            pb.file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| sources[0].display_name())
        };
        sanitize_output_stem(&raw_name)
    } else {
        let dir_name = parent_dir.display_name();
        sanitize_output_stem(&dir_name)
    };

    let ext = format.extension();
    let parent_pb = PathBuf::from(parent_dir.to_os_string());
    let first = parent_pb.join(format!("{base_stem}{ext}"));
    if !first.exists() {
        return WidePath::from_os_str(first.as_os_str());
    }
    for n in 2u32..10_000 {
        let cand = parent_pb.join(format!("{base_stem} ({n}){ext}"));
        if !cand.exists() {
            return WidePath::from_os_str(cand.as_os_str());
        }
    }
    WidePath::from_os_str(first.as_os_str())
}

pub fn sanitize_windows_fs_segment(seg: &str) -> String {
    let mut sanitized = String::with_capacity(seg.len());
    for ch in seg.chars() {
        let illegal = matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            || (ch as u32) < 0x20;
        sanitized.push(if illegal { '_' } else { ch });
    }
    let trimmed = sanitized.trim_end_matches([' ', '.']);
    if trimmed.is_empty() {
        "_".to_string()
    } else if is_windows_reserved_name(trimmed) {
        format!("_{trimmed}")
    } else {
        trimmed.to_string()
    }
}

fn sanitize_output_stem(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches([' ', '.']);
    if trimmed.is_empty() || trimmed.contains(':') || is_windows_reserved_name(trimmed) {
        "Archive".to_string()
    } else {
        sanitize_windows_fs_segment(trimmed)
    }
}

pub fn unique_extract_subfolder(archive_path: &WidePath) -> WidePath {
    let archive_pb = PathBuf::from(archive_path.to_os_string());
    let parent = archive_pb
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let raw_stem = archive_pb
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Extracted".to_string());
    let stem = sanitize_output_stem(&raw_stem);

    let first = parent.join(&stem);
    if !first.exists() || first.is_dir() {
        return WidePath::from_os_str(first.as_os_str());
    }
    for n in 2u32..10_000 {
        let cand = parent.join(format!("{stem} ({n})"));
        if !cand.exists() || cand.is_dir() {
            return WidePath::from_os_str(cand.as_os_str());
        }
    }
    WidePath::from_os_str(first.as_os_str())
}

#[derive(Clone)]
struct DirChildItem {
    name: String,
    is_dir: bool,
    size: u64,
    modified_ft: u64,
}

pub fn enumerate_archive_dir(
    archive_path: &WidePath,
    inner_dir: &str,
    cancel: &Arc<AtomicBool>,
) -> Result<RawBatch, String> {
    let format =
        is_archive_path(archive_path).ok_or_else(|| "Unsupported archive format.".to_string())?;
    let target_segs: Vec<String> = normalize_inner_dir(inner_dir)
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();

    let mut children: HashMap<String, DirChildItem> = HashMap::new();
    let archive_pb = PathBuf::from(archive_path.to_os_string());

    match format {
        ArchiveFormat::Zip => {
            let file =
                File::open(&archive_pb).map_err(|e| format!("Failed to open ZIP archive: {e}"))?;
            let mut zip = ZipArchive::new(BufReader::new(file))
                .map_err(|e| format!("Invalid ZIP archive: {e}"))?;
            let total = zip.len();
            for i in 0..total {
                if (i & 127) == 0 && cancel.load(Ordering::Acquire) {
                    return Err("Cancelled.".to_string());
                }
                let entry = zip
                    .by_index_raw(i)
                    .map_err(|e| format!("Failed to read ZIP entry: {e}"))?;
                let is_dir_entry = entry.is_dir();
                let size = entry.size();
                let mtime_ft = entry.last_modified().map(zip_datetime_to_ft).unwrap_or(0);
                if let Ok(name) = entry.name()
                    && let Some(segs) = sanitize_archive_member_path(&name)
                {
                    record_direct_child(
                        &mut children,
                        &target_segs,
                        &segs,
                        is_dir_entry,
                        size,
                        mtime_ft,
                    );
                }
            }
        }
        ArchiveFormat::SevenZ => {
            let archive = Archive::open_with_password(&archive_pb, &Password::empty())
                .map_err(|e| format!("Failed to open 7z archive: {e}"))?;
            for (i, entry) in archive.files.iter().enumerate() {
                if (i & 127) == 0 && cancel.load(Ordering::Acquire) {
                    return Err("Cancelled.".to_string());
                }
                if entry.is_anti_item {
                    continue;
                }
                let mtime_ft = if entry.has_last_modified_date {
                    u64::from(entry.last_modified_date)
                } else {
                    0
                };
                if let Some(segs) = sanitize_archive_member_path(entry.name()) {
                    record_direct_child(
                        &mut children,
                        &target_segs,
                        &segs,
                        entry.is_directory(),
                        entry.size(),
                        mtime_ft,
                    );
                }
            }
        }
    }

    let mut name_arena = Vec::with_capacity(children.len() * 16);
    let mut entries = Vec::with_capacity(children.len());
    for item in children.into_values() {
        let name_u16: Vec<u16> = item.name.encode_utf16().collect();
        let Ok(name_len) = u16::try_from(name_u16.len()) else {
            continue;
        };
        let Ok(name_offset) = u32::try_from(name_arena.len()) else {
            break;
        };
        let ext_offset = compute_ext_offset(&name_u16, item.is_dir);
        name_arena.extend_from_slice(&name_u16);
        entries.push(EntryRecord {
            name_offset,
            name_len,
            ext_offset,
            attrs: if item.is_dir {
                FILE_ATTR_DIRECTORY
            } else {
                FILE_ATTR_ARCHIVE
            },
            reparse_tag: 0,
            size: if item.is_dir { 0 } else { item.size },
            modified_ft: item.modified_ft,
        });
    }

    Ok(RawBatch {
        name_arena,
        entries,
        recycle_meta: None,
    })
}

fn record_direct_child(
    children: &mut HashMap<String, DirChildItem>,
    prefix: &[String],
    member_segs: &[String],
    member_is_dir: bool,
    size: u64,
    modified_ft: u64,
) {
    if member_segs.len() <= prefix.len() {
        return;
    }
    for (p, m) in prefix.iter().zip(member_segs.iter()) {
        if !p.eq_ignore_ascii_case(m) {
            return;
        }
    }
    let child_name = &member_segs[prefix.len()];
    let is_direct_leaf = member_segs.len() == prefix.len() + 1;
    let is_dir = !is_direct_leaf || member_is_dir;
    let key = child_name.to_ascii_lowercase();

    match children.get_mut(&key) {
        Some(existing) => {
            if is_dir && !existing.is_dir {
                existing.is_dir = true;
                existing.size = 0;
            }
            if is_direct_leaf && modified_ft > existing.modified_ft {
                existing.modified_ft = modified_ft;
            }
        }
        None => {
            children.insert(
                key,
                DirChildItem {
                    name: child_name.clone(),
                    is_dir,
                    size: if is_dir { 0 } else { size },
                    modified_ft,
                },
            );
        }
    }
}

pub fn extract_archive_entry_to_temp(
    archive_path: &WidePath,
    inner_path: &str,
) -> Result<WidePath, String> {
    let format =
        is_archive_path(archive_path).ok_or_else(|| "Unsupported archive format.".to_string())?;
    let target_segs = sanitize_archive_member_path(inner_path)
        .ok_or_else(|| "Invalid archive entry path.".to_string())?;

    let archive_pb = PathBuf::from(archive_path.to_os_string());
    let meta =
        fs::metadata(&archive_pb).map_err(|e| format!("Cannot read archive metadata: {e}"))?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let hash = fnv1a_64(&format!(
        "{}|{}|{}",
        archive_path.to_string_lossy().to_ascii_lowercase(),
        meta.len(),
        mtime_ns
    ));

    let mut out_pb = std::env::temp_dir()
        .join(PREVIEW_TEMP_SUBDIR)
        .join(format!("{hash:016x}"));
    for seg in &target_segs {
        out_pb.push(sanitize_windows_fs_segment(seg));
    }
    if out_pb.is_file() {
        return Ok(WidePath::from_os_str(out_pb.as_os_str()));
    }
    if let Some(parent) = out_pb.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to prepare preview directory: {e}"))?;
    }

    let tmp_pb = out_pb.with_extension("lctmp");
    match format {
        ArchiveFormat::Zip => {
            let file =
                File::open(&archive_pb).map_err(|e| format!("Failed to open ZIP archive: {e}"))?;
            let mut zip = ZipArchive::new(BufReader::new(file))
                .map_err(|e| format!("Invalid ZIP archive: {e}"))?;
            let mut found_idx = None;
            for i in 0..zip.len() {
                if let Ok(raw) = zip.by_index_raw(i)
                    && !raw.is_dir()
                    && let Ok(name) = raw.name()
                    && let Some(segs) = sanitize_archive_member_path(&name)
                    && segs_eq_ci(&segs, &target_segs)
                {
                    found_idx = Some(i);
                    break;
                }
            }
            let idx = found_idx.ok_or_else(|| "Archive entry not found.".to_string())?;
            let mut entry = zip
                .by_index(idx)
                .map_err(|e| format!("Failed to open ZIP entry: {e}"))?;
            let mut out = File::create(&tmp_pb)
                .map_err(|e| format!("Failed to create preview temp file: {e}"))?;
            io::copy(&mut entry, &mut out)
                .map_err(|e| format!("Failed to extract ZIP entry: {e}"))?;
            out.flush()
                .map_err(|e| format!("Failed to flush preview file: {e}"))?;
        }
        ArchiveFormat::SevenZ => {
            let mut sz = ArchiveReader::open(&archive_pb, Password::empty())
                .map_err(|e| format!("Failed to open 7z archive: {e}"))?;
            let mut extracted = false;
            let mut copy_err: Option<String> = None;
            sz.for_each_entries(|entry, reader| {
                if entry.is_directory() || entry.is_anti_item {
                    return Ok(true);
                }
                let Some(segs) = sanitize_archive_member_path(entry.name()) else {
                    return Ok(true);
                };
                if !segs_eq_ci(&segs, &target_segs) {
                    return Ok(true);
                }
                match File::create(&tmp_pb) {
                    Ok(mut out) => {
                        if let Err(e) = io::copy(reader, &mut out).and_then(|_| out.flush()) {
                            copy_err = Some(format!("Failed to extract 7z entry: {e}"));
                        } else {
                            extracted = true;
                        }
                    }
                    Err(e) => {
                        copy_err = Some(format!("Failed to create preview temp file: {e}"));
                    }
                }
                Ok(false)
            })
            .map_err(|e| format!("Failed reading 7z archive: {e}"))?;
            if let Some(err) = copy_err {
                let _ = fs::remove_file(&tmp_pb);
                return Err(err);
            }
            if !extracted {
                let _ = fs::remove_file(&tmp_pb);
                return Err("Archive entry not found.".to_string());
            }
        }
    }

    if let Err(e) = fs::rename(&tmp_pb, &out_pb) {
        if out_pb.is_file() {
            let _ = fs::remove_file(&tmp_pb);
        } else {
            let _ = fs::remove_file(&tmp_pb);
            return Err(format!("Failed to finalize preview file: {e}"));
        }
    }
    Ok(WidePath::from_os_str(out_pb.as_os_str()))
}

pub fn cleanup_archive_preview_temp() {
    let dir = std::env::temp_dir().join(PREVIEW_TEMP_SUBDIR);
    let _ = fs::remove_dir_all(dir);
}

#[derive(Clone)]
struct PendingCompressEntry {
    disk_path: PathBuf,
    archive_name: String,
    is_dir: bool,
    size: u64,
    modified: Option<SystemTime>,
}

pub fn compress_to_archive_sta(
    sources: &[WidePath],
    dest_archive: &WidePath,
    format: ArchiveFormat,
    ctrl: &TransferControl,
) -> (Vec<ItemOutcome>, Vec<WidePath>, Option<String>) {
    let mut outcomes = Vec::new();
    let affected = dest_archive.parent().into_iter().collect::<Vec<_>>();
    let dest_str = dest_archive.to_string_lossy();

    ctrl.update_state(|s| {
        s.phase = TransferPhase::Scanning;
        s.dest_dir = dest_str.clone();
    });

    let mut items = Vec::new();
    let mut total_files = 0u64;
    let mut total_bytes = 0u64;
    for src in sources {
        let (cancelled, _) = ctrl.wait_if_paused_or_cancelled();
        if cancelled {
            ctrl.update_state(|s| s.phase = TransferPhase::Done);
            return (outcomes, affected, None);
        }
        let src_pb = PathBuf::from(src.to_os_string());
        let root_name = src.display_name();
        if let Err(err) = collect_compress_entries(
            &src_pb,
            &root_name,
            ctrl,
            &mut items,
            &mut total_files,
            &mut total_bytes,
        ) {
            ctrl.update_state(|s| s.phase = TransferPhase::Done);
            return (outcomes, affected, Some(err));
        }
    }

    if ctrl.is_cancelled() {
        ctrl.update_state(|s| s.phase = TransferPhase::Done);
        return (outcomes, affected, None);
    }

    ctrl.update_state(|s| {
        s.phase = if s.is_paused {
            TransferPhase::Paused
        } else {
            TransferPhase::Transferring
        };
        s.files_total = total_files.max(1);
        s.bytes_total = total_bytes;
    });

    let dest_pb = PathBuf::from(dest_archive.to_os_string());
    if let Some(parent) = dest_pb.parent()
        && let Err(e) = fs::create_dir_all(parent)
    {
        ctrl.update_state(|s| s.phase = TransferPhase::Done);
        return (
            outcomes,
            affected,
            Some(format!("Failed to create destination folder: {e}")),
        );
    }

    let tmp_name = format!(
        "{}.lctmp.{}",
        dest_pb
            .file_name()
            .map(|s| s.to_string_lossy())
            .unwrap_or_default(),
        std::process::id()
    );
    let tmp_pb = dest_pb
        .parent()
        .map(|p| p.join(&tmp_name))
        .unwrap_or_else(|| PathBuf::from(&tmp_name));

    let write_res = match format {
        ArchiveFormat::Zip => write_zip_archive(&tmp_pb, &items, ctrl, &dest_str, &mut outcomes),
        ArchiveFormat::SevenZ => {
            write_sevenz_archive(&tmp_pb, &items, ctrl, &dest_str, &mut outcomes)
        }
    };

    if ctrl.is_cancelled() || write_res.is_err() {
        let _ = fs::remove_file(&tmp_pb);
        ctrl.update_state(|s| s.phase = TransferPhase::Done);
        return (outcomes, affected, write_res.err());
    }

    if dest_pb.exists() {
        let _ = fs::remove_file(&dest_pb);
    }
    if let Err(e) = fs::rename(&tmp_pb, &dest_pb) {
        let _ = fs::remove_file(&tmp_pb);
        ctrl.update_state(|s| s.phase = TransferPhase::Done);
        return (
            outcomes,
            affected,
            Some(format!("Failed to finalize archive '{}': {e}", dest_str)),
        );
    }

    ctrl.update_state(|s| {
        s.phase = TransferPhase::Done;
        s.files_done = s.files_total;
        s.bytes_done = s.bytes_total;
    });
    (outcomes, affected, None)
}

fn collect_compress_entries(
    disk_path: &Path,
    archive_name: &str,
    ctrl: &TransferControl,
    out: &mut Vec<PendingCompressEntry>,
    total_files: &mut u64,
    total_bytes: &mut u64,
) -> Result<(), String> {
    let (cancelled, _) = ctrl.wait_if_paused_or_cancelled();
    if cancelled {
        return Ok(());
    }
    let meta = fs::symlink_metadata(disk_path)
        .map_err(|e| format!("Cannot read '{}': {e}", disk_path.display()))?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    let norm_name = archive_name.replace('\\', "/");
    let modified = meta.modified().ok();
    if meta.is_dir() {
        out.push(PendingCompressEntry {
            disk_path: disk_path.to_path_buf(),
            archive_name: norm_name.clone(),
            is_dir: true,
            size: 0,
            modified,
        });
        let rd = fs::read_dir(disk_path)
            .map_err(|e| format!("Cannot read folder '{}': {e}", disk_path.display()))?;
        for entry_res in rd {
            let entry = entry_res.map_err(|e| format!("Directory read error: {e}"))?;
            let child_name = entry.file_name().to_string_lossy().into_owned();
            let child_arch = format!("{norm_name}/{child_name}");
            collect_compress_entries(
                &entry.path(),
                &child_arch,
                ctrl,
                out,
                total_files,
                total_bytes,
            )?;
            if ctrl.is_cancelled() {
                return Ok(());
            }
        }
    } else if meta.is_file() {
        let len = meta.len();
        *total_files += 1;
        *total_bytes = total_bytes.saturating_add(len);
        ctrl.update_state(|s| {
            s.files_total = *total_files;
            s.bytes_total = *total_bytes;
        });
        out.push(PendingCompressEntry {
            disk_path: disk_path.to_path_buf(),
            archive_name: norm_name,
            is_dir: false,
            size: len,
            modified,
        });
    }
    Ok(())
}

fn write_zip_archive(
    tmp_pb: &Path,
    items: &[PendingCompressEntry],
    ctrl: &TransferControl,
    dest_str: &str,
    outcomes: &mut Vec<ItemOutcome>,
) -> Result<(), String> {
    let out_file =
        File::create(tmp_pb).map_err(|e| format!("Failed to create archive file: {e}"))?;
    let mut writer = ZipWriter::new(BufWriter::new(out_file));
    let mut buf = vec![0u8; IO_CHUNK_BYTES];
    let start = Instant::now();
    let mut paused_dur = Duration::ZERO;
    let mut last_publish = Instant::now() - PROGRESS_INTERVAL;
    let mut bytes_done = 0u64;
    let mut files_done = 0u64;

    for item in items {
        let (cancelled, wait_dur) = ctrl.wait_if_paused_or_cancelled();
        paused_dur += wait_dur;
        if cancelled {
            outcomes.push(ItemOutcome {
                source: item.disk_path.to_string_lossy().into_owned(),
                destination: Some(dest_str.to_string()),
                status: ItemStatus::Cancelled,
            });
            return Ok(());
        }

        let zip_time = item
            .modified
            .and_then(system_time_to_zip_datetime)
            .unwrap_or_default();
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .last_modified_time(zip_time);

        if item.is_dir {
            writer
                .add_directory(&item.archive_name, opts)
                .map_err(|e| format!("Failed to add folder '{}': {e}", item.archive_name))?;
            continue;
        }

        ctrl.update_state(|s| {
            s.current_item = item.archive_name.clone();
            s.current_file_done = 0;
            s.current_file_total = item.size;
        });
        writer
            .start_file(&item.archive_name, opts)
            .map_err(|e| format!("Failed to add file '{}': {e}", item.archive_name))?;
        let mut src = File::open(&item.disk_path)
            .map_err(|e| format!("Failed to open '{}': {e}", item.disk_path.display()))?;
        let mut file_done = 0u64;
        loop {
            let (cancelled, wait_dur) = ctrl.wait_if_paused_or_cancelled();
            paused_dur += wait_dur;
            if cancelled {
                outcomes.push(ItemOutcome {
                    source: item.disk_path.to_string_lossy().into_owned(),
                    destination: Some(dest_str.to_string()),
                    status: ItemStatus::Cancelled,
                });
                return Ok(());
            }
            let n = src
                .read(&mut buf)
                .map_err(|e| format!("Read error on '{}': {e}", item.disk_path.display()))?;
            if n == 0 {
                break;
            }
            writer
                .write_all(&buf[..n])
                .map_err(|e| format!("ZIP write error: {e}"))?;
            file_done = file_done.saturating_add(n as u64);
            bytes_done = bytes_done.saturating_add(n as u64);
            if last_publish.elapsed() >= PROGRESS_INTERVAL {
                last_publish = Instant::now();
                publish_progress(
                    ctrl, files_done, bytes_done, file_done, item.size, start, paused_dur,
                );
            }
        }
        files_done += 1;
        publish_progress(
            ctrl, files_done, bytes_done, item.size, item.size, start, paused_dur,
        );
        outcomes.push(ItemOutcome {
            source: item.disk_path.to_string_lossy().into_owned(),
            destination: Some(dest_str.to_string()),
            status: ItemStatus::Completed,
        });
    }

    writer
        .finish()
        .map_err(|e| format!("Failed to finish ZIP archive: {e}"))?;
    Ok(())
}

struct ProgressRead<'a> {
    inner: File,
    ctrl: &'a TransferControl,
    file_done: u64,
    file_total: u64,
    bytes_done: &'a mut u64,
    files_done: u64,
    start: Instant,
    paused_dur: &'a mut Duration,
    last_publish: &'a mut Instant,
}

impl Read for ProgressRead<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let (cancelled, wait_dur) = self.ctrl.wait_if_paused_or_cancelled();
        *self.paused_dur += wait_dur;
        if cancelled {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Cancelled"));
        }
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.file_done = self.file_done.saturating_add(n as u64);
            *self.bytes_done = self.bytes_done.saturating_add(n as u64);
            if self.last_publish.elapsed() >= PROGRESS_INTERVAL {
                *self.last_publish = Instant::now();
                publish_progress(
                    self.ctrl,
                    self.files_done,
                    *self.bytes_done,
                    self.file_done,
                    self.file_total,
                    self.start,
                    *self.paused_dur,
                );
            }
        }
        Ok(n)
    }
}

fn write_sevenz_archive(
    tmp_pb: &Path,
    items: &[PendingCompressEntry],
    ctrl: &TransferControl,
    dest_str: &str,
    outcomes: &mut Vec<ItemOutcome>,
) -> Result<(), String> {
    let mut writer =
        ArchiveWriter::create(tmp_pb).map_err(|e| format!("Failed to create 7z archive: {e}"))?;
    let start = Instant::now();
    let mut paused_dur = Duration::ZERO;
    let mut last_publish = Instant::now() - PROGRESS_INTERVAL;
    let mut bytes_done = 0u64;
    let mut files_done = 0u64;

    for item in items {
        let (cancelled, wait_dur) = ctrl.wait_if_paused_or_cancelled();
        paused_dur += wait_dur;
        if cancelled {
            outcomes.push(ItemOutcome {
                source: item.disk_path.to_string_lossy().into_owned(),
                destination: Some(dest_str.to_string()),
                status: ItemStatus::Cancelled,
            });
            return Ok(());
        }

        let entry = ArchiveEntry::from_path(&item.disk_path, item.archive_name.clone());
        if item.is_dir {
            writer
                .push_archive_entry::<File>(entry, None)
                .map_err(|e| format!("Failed to add 7z folder '{}': {e}", item.archive_name))?;
            continue;
        }

        ctrl.update_state(|s| {
            s.current_item = item.archive_name.clone();
            s.current_file_done = 0;
            s.current_file_total = item.size;
        });

        let src = File::open(&item.disk_path)
            .map_err(|e| format!("Failed to open '{}': {e}", item.disk_path.display()))?;
        let pr = ProgressRead {
            inner: src,
            ctrl,
            file_done: 0,
            file_total: item.size,
            bytes_done: &mut bytes_done,
            files_done,
            start,
            paused_dur: &mut paused_dur,
            last_publish: &mut last_publish,
        };
        if let Err(e) = writer.push_archive_entry(entry, Some(pr)) {
            if ctrl.is_cancelled() {
                outcomes.push(ItemOutcome {
                    source: item.disk_path.to_string_lossy().into_owned(),
                    destination: Some(dest_str.to_string()),
                    status: ItemStatus::Cancelled,
                });
                return Ok(());
            }
            return Err(format!("Failed to compress '{}': {e}", item.archive_name));
        }

        files_done += 1;
        publish_progress(
            ctrl, files_done, bytes_done, item.size, item.size, start, paused_dur,
        );
        outcomes.push(ItemOutcome {
            source: item.disk_path.to_string_lossy().into_owned(),
            destination: Some(dest_str.to_string()),
            status: ItemStatus::Completed,
        });
    }

    writer
        .finish()
        .map_err(|e| format!("Failed to finish 7z archive: {e}"))?;
    Ok(())
}

pub fn extract_archive_sta(
    archive_path: &WidePath,
    dest_dir: &WidePath,
    inner_filter: &[String],
    owner: HWND,
    ctrl: &TransferControl,
) -> (Vec<ItemOutcome>, Vec<WidePath>, Option<String>) {
    let mut outcomes = Vec::new();
    let affected = vec![dest_dir.clone()];
    let Some(format) = is_archive_path(archive_path) else {
        ctrl.update_state(|s| s.phase = TransferPhase::Done);
        return (
            outcomes,
            affected,
            Some("Unsupported archive format.".to_string()),
        );
    };

    let parsed_filters: Vec<Vec<String>> = inner_filter
        .iter()
        .filter_map(|raw| sanitize_archive_member_path(raw))
        .collect();
    let common_prefix_len = common_parent_prefix_len(&parsed_filters);

    ctrl.update_state(|s| {
        s.phase = TransferPhase::Scanning;
        s.source_dir = archive_path.to_string_lossy();
        s.dest_dir = dest_dir.to_string_lossy();
    });

    let dest_pb = PathBuf::from(dest_dir.to_os_string());
    if let Err(e) = fs::create_dir_all(&dest_pb) {
        ctrl.update_state(|s| s.phase = TransferPhase::Done);
        return (
            outcomes,
            affected,
            Some(format!("Failed to create destination folder: {e}")),
        );
    }

    let archive_pb = PathBuf::from(archive_path.to_os_string());
    let mut conflict_policy: Option<ConflictResolution> = None;

    let res = match format {
        ArchiveFormat::Zip => extract_zip_sta(
            &archive_pb,
            &dest_pb,
            &parsed_filters,
            common_prefix_len,
            owner,
            ctrl,
            &mut conflict_policy,
            &mut outcomes,
        ),
        ArchiveFormat::SevenZ => extract_sevenz_sta(
            &archive_pb,
            &dest_pb,
            &parsed_filters,
            common_prefix_len,
            owner,
            ctrl,
            &mut conflict_policy,
            &mut outcomes,
        ),
    };

    ctrl.update_state(|s| {
        s.phase = TransferPhase::Done;
        if !s.is_cancelled && res.is_ok() {
            s.files_done = s.files_total;
            s.bytes_done = s.bytes_total;
        }
    });

    (outcomes, affected, res.err())
}

#[allow(clippy::too_many_arguments)]
fn extract_zip_sta(
    archive_pb: &Path,
    dest_pb: &Path,
    filters: &[Vec<String>],
    common_prefix_len: usize,
    owner: HWND,
    ctrl: &TransferControl,
    conflict_policy: &mut Option<ConflictResolution>,
    outcomes: &mut Vec<ItemOutcome>,
) -> Result<(), String> {
    let file = File::open(archive_pb).map_err(|e| format!("Failed to open ZIP archive: {e}"))?;
    let mut zip =
        ZipArchive::new(BufReader::new(file)).map_err(|e| format!("Invalid ZIP archive: {e}"))?;

    let mut total_files = 0u64;
    let mut total_bytes = 0u64;
    let mut indices = Vec::new();
    for i in 0..zip.len() {
        let raw = zip
            .by_index_raw(i)
            .map_err(|e| format!("Failed reading ZIP header: {e}"))?;
        let Ok(name) = raw.name() else {
            continue;
        };
        let Some(segs) = sanitize_archive_member_path(&name) else {
            continue;
        };
        if !member_matches_filters(&segs, filters) {
            continue;
        }
        if !raw.is_dir() {
            total_files += 1;
            total_bytes = total_bytes.saturating_add(raw.size());
        }
        indices.push((i, segs, raw.is_dir(), raw.size(), raw.last_modified()));
    }

    ctrl.update_state(|s| {
        s.phase = if s.is_paused {
            TransferPhase::Paused
        } else {
            TransferPhase::Transferring
        };
        s.files_total = total_files.max(1);
        s.bytes_total = total_bytes;
    });

    let mut buf = vec![0u8; IO_CHUNK_BYTES];
    let start = Instant::now();
    let mut paused_dur = Duration::ZERO;
    let mut last_publish = Instant::now() - PROGRESS_INTERVAL;
    let mut bytes_done = 0u64;
    let mut files_done = 0u64;

    for (idx, segs, is_dir, size, mtime_opt) in indices {
        let (cancelled, wait_dur) = ctrl.wait_if_paused_or_cancelled();
        paused_dur += wait_dur;
        if cancelled {
            return Ok(());
        }
        let rel_segs = &segs[common_prefix_len.min(segs.len().saturating_sub(1))..];
        let Some(target_pb) = resolve_rel_path(dest_pb, rel_segs) else {
            continue;
        };
        if is_dir {
            fs::create_dir_all(&target_pb)
                .map_err(|e| format!("Failed to create folder '{}': {e}", target_pb.display()))?;
            continue;
        }

        let mtime_ft = mtime_opt.map(zip_datetime_to_ft).unwrap_or(0);
        let Some(final_pb) = resolve_extract_conflict(
            &target_pb,
            size,
            mtime_ft,
            owner,
            ctrl,
            conflict_policy,
            outcomes,
            &segs.join("/"),
        ) else {
            if ctrl.is_cancelled() {
                return Ok(());
            }
            files_done += 1;
            bytes_done = bytes_done.saturating_add(size);
            continue;
        };

        if let Some(parent) = final_pb.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create folder '{}': {e}", parent.display()))?;
        }

        ctrl.update_state(|s| {
            s.current_item = segs.join("/");
            s.current_file_done = 0;
            s.current_file_total = size;
        });

        let mut entry = zip
            .by_index(idx)
            .map_err(|e| format!("Failed to open ZIP entry: {e}"))?;
        let mut out = File::create(&final_pb)
            .map_err(|e| format!("Failed to create '{}': {e}", final_pb.display()))?;
        let mut file_done = 0u64;
        loop {
            let (cancelled, wait_dur) = ctrl.wait_if_paused_or_cancelled();
            paused_dur += wait_dur;
            if cancelled {
                drop(out);
                let _ = fs::remove_file(&final_pb);
                outcomes.push(ItemOutcome {
                    source: segs.join("/"),
                    destination: Some(final_pb.to_string_lossy().into_owned()),
                    status: ItemStatus::Cancelled,
                });
                return Ok(());
            }
            let n = entry
                .read(&mut buf)
                .map_err(|e| format!("Failed reading ZIP entry: {e}"))?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])
                .map_err(|e| format!("Failed writing '{}': {e}", final_pb.display()))?;
            file_done = file_done.saturating_add(n as u64);
            bytes_done = bytes_done.saturating_add(n as u64);
            if last_publish.elapsed() >= PROGRESS_INTERVAL {
                last_publish = Instant::now();
                publish_progress(
                    ctrl, files_done, bytes_done, file_done, size, start, paused_dur,
                );
            }
        }
        out.flush()
            .map_err(|e| format!("Failed flushing '{}': {e}", final_pb.display()))?;
        files_done += 1;
        publish_progress(ctrl, files_done, bytes_done, size, size, start, paused_dur);
        outcomes.push(ItemOutcome {
            source: segs.join("/"),
            destination: Some(final_pb.to_string_lossy().into_owned()),
            status: ItemStatus::Completed,
        });
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn extract_sevenz_sta(
    archive_pb: &Path,
    dest_pb: &Path,
    filters: &[Vec<String>],
    common_prefix_len: usize,
    owner: HWND,
    ctrl: &TransferControl,
    conflict_policy: &mut Option<ConflictResolution>,
    outcomes: &mut Vec<ItemOutcome>,
) -> Result<(), String> {
    let mut sz = ArchiveReader::open(archive_pb, Password::empty())
        .map_err(|e| format!("Failed to open 7z archive: {e}"))?;

    let mut total_files = 0u64;
    let mut total_bytes = 0u64;
    for entry in &sz.archive().files {
        if entry.is_anti_item {
            continue;
        }
        let Some(segs) = sanitize_archive_member_path(entry.name()) else {
            continue;
        };
        if !member_matches_filters(&segs, filters) {
            continue;
        }
        if !entry.is_directory() {
            total_files += 1;
            total_bytes = total_bytes.saturating_add(entry.size());
        }
    }

    ctrl.update_state(|s| {
        s.phase = if s.is_paused {
            TransferPhase::Paused
        } else {
            TransferPhase::Transferring
        };
        s.files_total = total_files.max(1);
        s.bytes_total = total_bytes;
    });

    let mut buf = vec![0u8; IO_CHUNK_BYTES];
    let start = Instant::now();
    let mut paused_dur = Duration::ZERO;
    let mut last_publish = Instant::now() - PROGRESS_INTERVAL;
    let mut bytes_done = 0u64;
    let mut files_done = 0u64;
    let mut io_err: Option<String> = None;

    sz.for_each_entries(|entry, reader| {
        let (cancelled, wait_dur) = ctrl.wait_if_paused_or_cancelled();
        paused_dur += wait_dur;
        if cancelled {
            return Ok(false);
        }
        if entry.is_anti_item {
            return Ok(true);
        }
        let Some(segs) = sanitize_archive_member_path(entry.name()) else {
            return Ok(true);
        };
        if !member_matches_filters(&segs, filters) {
            return Ok(true);
        }
        let rel_segs = &segs[common_prefix_len.min(segs.len().saturating_sub(1))..];
        let Some(target_pb) = resolve_rel_path(dest_pb, rel_segs) else {
            return Ok(true);
        };

        if entry.is_directory() {
            if let Err(e) = fs::create_dir_all(&target_pb) {
                io_err = Some(format!(
                    "Failed to create folder '{}': {e}",
                    target_pb.display()
                ));
                return Ok(false);
            }
            return Ok(true);
        }

        let mtime_ft = if entry.has_last_modified_date {
            u64::from(entry.last_modified_date)
        } else {
            0
        };
        let Some(final_pb) = resolve_extract_conflict(
            &target_pb,
            entry.size(),
            mtime_ft,
            owner,
            ctrl,
            conflict_policy,
            outcomes,
            &segs.join("/"),
        ) else {
            if ctrl.is_cancelled() {
                return Ok(false);
            }
            files_done += 1;
            bytes_done = bytes_done.saturating_add(entry.size());
            return Ok(true);
        };

        if let Some(parent) = final_pb.parent()
            && let Err(e) = fs::create_dir_all(parent)
        {
            io_err = Some(format!(
                "Failed to create folder '{}': {e}",
                parent.display()
            ));
            return Ok(false);
        }

        ctrl.update_state(|s| {
            s.current_item = segs.join("/");
            s.current_file_done = 0;
            s.current_file_total = entry.size();
        });

        let mut out = match File::create(&final_pb) {
            Ok(f) => f,
            Err(e) => {
                io_err = Some(format!("Failed to create '{}': {e}", final_pb.display()));
                return Ok(false);
            }
        };

        let mut file_done = 0u64;
        loop {
            let (cancelled, wait_dur) = ctrl.wait_if_paused_or_cancelled();
            paused_dur += wait_dur;
            if cancelled {
                drop(out);
                let _ = fs::remove_file(&final_pb);
                outcomes.push(ItemOutcome {
                    source: segs.join("/"),
                    destination: Some(final_pb.to_string_lossy().into_owned()),
                    status: ItemStatus::Cancelled,
                });
                return Ok(false);
            }
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if let Err(e) = out.write_all(&buf[..n]) {
                        io_err = Some(format!("Failed writing '{}': {e}", final_pb.display()));
                        return Ok(false);
                    }
                    file_done = file_done.saturating_add(n as u64);
                    bytes_done = bytes_done.saturating_add(n as u64);
                    if last_publish.elapsed() >= PROGRESS_INTERVAL {
                        last_publish = Instant::now();
                        publish_progress(
                            ctrl,
                            files_done,
                            bytes_done,
                            file_done,
                            entry.size(),
                            start,
                            paused_dur,
                        );
                    }
                }
                Err(e) => {
                    io_err = Some(format!("Failed decompressing '{}': {e}", entry.name()));
                    return Ok(false);
                }
            }
        }
        if let Err(e) = out.flush() {
            io_err = Some(format!("Failed flushing '{}': {e}", final_pb.display()));
            return Ok(false);
        }
        files_done += 1;
        publish_progress(
            ctrl,
            files_done,
            bytes_done,
            entry.size(),
            entry.size(),
            start,
            paused_dur,
        );
        outcomes.push(ItemOutcome {
            source: segs.join("/"),
            destination: Some(final_pb.to_string_lossy().into_owned()),
            status: ItemStatus::Completed,
        });
        Ok(true)
    })
    .map_err(|e| format!("Failed reading 7z archive: {e}"))?;

    if let Some(err) = io_err {
        return Err(err);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn resolve_extract_conflict(
    target_pb: &Path,
    src_size: u64,
    src_mtime_ft: u64,
    owner: HWND,
    ctrl: &TransferControl,
    policy: &mut Option<ConflictResolution>,
    outcomes: &mut Vec<ItemOutcome>,
    source_label: &str,
) -> Option<PathBuf> {
    if !target_pb.exists() {
        return Some(target_pb.to_path_buf());
    }

    let resolution = if let Some(p) = *policy {
        p
    } else {
        let (dst_size, dst_mtime_ft) = fs::metadata(target_pb)
            .map(|m| {
                let ft = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| (d.as_secs() + EPOCH_DIFF_SECS) * WIN_TICKS_PER_SEC)
                    .unwrap_or(0);
                (m.len(), ft)
            })
            .unwrap_or((0, 0));
        let prompt = crate::shell::transfer::ConflictPrompt {
            file_name: target_pb
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
            dst_path: target_pb.to_string_lossy().into_owned(),
            src_size,
            dst_size,
            src_modified_ft: src_mtime_ft,
            dst_modified_ft: dst_mtime_ft,
        };
        let dec = ctrl.ask_conflict(prompt, owner);
        if dec.apply_all && dec.resolution != ConflictResolution::Cancel {
            *policy = Some(dec.resolution);
        }
        dec.resolution
    };

    match resolution {
        ConflictResolution::Replace => Some(target_pb.to_path_buf()),
        ConflictResolution::Skip => {
            outcomes.push(ItemOutcome {
                source: source_label.to_string(),
                destination: Some(target_pb.to_string_lossy().into_owned()),
                status: ItemStatus::Skipped,
            });
            None
        }
        ConflictResolution::KeepBoth => Some(unique_extract_file_path(target_pb)),
        ConflictResolution::Cancel => {
            ctrl.request_cancel();
            outcomes.push(ItemOutcome {
                source: source_label.to_string(),
                destination: Some(target_pb.to_string_lossy().into_owned()),
                status: ItemStatus::Cancelled,
            });
            None
        }
    }
}

fn unique_extract_file_path(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let ext = path
        .extension()
        .map(|s| format!(".{}", s.to_string_lossy()))
        .unwrap_or_default();
    for n in 2u32..10_000 {
        let cand = parent.join(format!("{stem} ({n}){ext}"));
        if !cand.exists() {
            return cand;
        }
    }
    path.to_path_buf()
}

fn common_parent_prefix_len(filters: &[Vec<String>]) -> usize {
    let Some(first) = filters.first() else {
        return 0;
    };
    let max_parent = first.len().saturating_sub(1);
    let mut prefix = &first[..max_parent];
    for f in &filters[1..] {
        let lim = f.len().saturating_sub(1).min(prefix.len());
        let mut matched = 0;
        while matched < lim && prefix[matched].eq_ignore_ascii_case(&f[matched]) {
            matched += 1;
        }
        prefix = &prefix[..matched];
    }
    prefix.len()
}

fn member_matches_filters(segs: &[String], filters: &[Vec<String>]) -> bool {
    if filters.is_empty() {
        return true;
    }
    filters.iter().any(|f| {
        if segs.len() < f.len() {
            return false;
        }
        segs[..f.len()]
            .iter()
            .zip(f.iter())
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
    })
}

fn resolve_rel_path(dest_pb: &Path, segs: &[String]) -> Option<PathBuf> {
    if segs.is_empty() {
        return None;
    }
    let mut pb = dest_pb.to_path_buf();
    for seg in segs {
        pb.push(sanitize_windows_fs_segment(seg));
    }
    Some(pb)
}

fn publish_progress(
    ctrl: &TransferControl,
    files_done: u64,
    bytes_done: u64,
    current_file_done: u64,
    current_file_total: u64,
    start: Instant,
    paused_dur: Duration,
) {
    let elapsed_secs = start.elapsed().saturating_sub(paused_dur).as_secs_f64();
    let snap = ctrl.snapshot();
    let (speed_bps, eta_secs) = if elapsed_secs >= 0.05 && bytes_done > 0 {
        let bps = bytes_done as f64 / elapsed_secs;
        let remaining = snap.bytes_total.saturating_sub(bytes_done);
        let eta = if bps > 1.0 {
            Some((remaining as f64 / bps).ceil() as u64)
        } else {
            None
        };
        (bps, eta)
    } else {
        (0.0, None)
    };
    ctrl.update_state(|s| {
        s.files_done = files_done;
        s.bytes_done = bytes_done;
        s.current_file_done = current_file_done;
        s.current_file_total = current_file_total;
        s.speed_bps = speed_bps;
        s.eta_secs = eta_secs;
    });
}

fn zip_datetime_to_ft(dt: ZipDateTime) -> u64 {
    let local_st = SYSTEMTIME {
        wYear: dt.year(),
        wMonth: dt.month() as u16,
        wDayOfWeek: 0,
        wDay: dt.day() as u16,
        wHour: dt.hour() as u16,
        wMinute: dt.minute() as u16,
        wSecond: dt.second() as u16,
        wMilliseconds: 0,
    };
    let mut utc_st = SYSTEMTIME::default();
    let mut ft = FILETIME::default();
    unsafe {
        if TzSpecificLocalTimeToSystemTime(None, &local_st, &mut utc_st).is_ok()
            && SystemTimeToFileTime(&utc_st, &mut ft).is_ok()
        {
            return ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
        }
    }
    0
}

fn system_time_to_zip_datetime(st: SystemTime) -> Option<ZipDateTime> {
    let dur = st.duration_since(UNIX_EPOCH).ok()?;
    let ticks = (dur.as_secs().checked_add(EPOCH_DIFF_SECS)?).checked_mul(WIN_TICKS_PER_SEC)?
        + (dur.subsec_nanos() as u64 / 100);
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut local_ft = FILETIME::default();
    let mut local_st = SYSTEMTIME::default();
    unsafe {
        FileTimeToLocalFileTime(&ft, &mut local_ft).ok()?;
        FileTimeToSystemTime(&local_ft, &mut local_st).ok()?;
    }
    ZipDateTime::from_date_and_time(
        local_st.wYear,
        local_st.wMonth as u8,
        local_st.wDay as u8,
        local_st.wHour as u8,
        local_st.wMinute as u8,
        local_st.wSecond as u8,
    )
    .ok()
}

fn segs_eq_ci(a: &[String], b: &[String]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .all(|(x, y)| x.eq_ignore_ascii_case(y))
}

fn fnv1a_64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

pub fn archive_stem(archive_path: &WidePath) -> String {
    let pb = PathBuf::from(archive_path.to_os_string());
    pb.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| archive_path.display_name())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::ops_sta::WriteVerb;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_test_dir(prefix: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("{prefix}_{}_{nonce}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn sanitize_archive_member_path_rejects_traversal_and_reserved_names() {
        assert!(sanitize_archive_member_path("../evil.txt").is_none());
        assert!(sanitize_archive_member_path("a/../../b.txt").is_none());
        assert!(sanitize_archive_member_path("/etc/passwd").is_none());
        assert!(sanitize_archive_member_path(r"\windows\system32\cmd.exe").is_none());
        assert!(sanitize_archive_member_path(r"C:\evil.txt").is_none());
        assert!(sanitize_archive_member_path("sub/CON.txt").is_none());
        assert!(sanitize_archive_member_path("nul").is_none());
        assert!(sanitize_archive_member_path("bad\x07name.txt").is_none());
        assert_eq!(
            sanitize_archive_member_path("docs/readme.txt"),
            Some(vec!["docs".to_string(), "readme.txt".to_string()])
        );
        assert_eq!(
            sanitize_archive_member_path(r"a\b\c.png/"),
            Some(vec!["a".to_string(), "b".to_string(), "c.png".to_string()])
        );
    }

    #[test]
    fn unique_archive_destination_avoids_collisions() {
        let dir = make_temp_test_dir("lc_arch_unique");
        let dir_wp = WidePath::from_os_str(dir.as_os_str());
        let src = dir.join("notes.txt");
        fs::write(&src, b"hello").unwrap();
        let src_wp = WidePath::from_os_str(src.as_os_str());

        let first =
            unique_archive_destination(std::slice::from_ref(&src_wp), &dir_wp, ArchiveFormat::Zip);
        assert_eq!(first.display_name(), "notes.zip");

        fs::write(dir.join("notes.zip"), b"dummy").unwrap();
        let second = unique_archive_destination(&[src_wp], &dir_wp, ArchiveFormat::Zip);
        assert_eq!(second.display_name(), "notes (2).zip");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zip_round_trip_compress_enumerate_preview_and_extract() {
        run_archive_round_trip(ArchiveFormat::Zip, "lc_zip_rt");
    }

    #[test]
    fn sevenz_round_trip_compress_enumerate_preview_and_extract() {
        run_archive_round_trip(ArchiveFormat::SevenZ, "lc_7z_rt");
    }

    fn run_archive_round_trip(format: ArchiveFormat, prefix: &str) {
        let root = make_temp_test_dir(prefix);
        let src_dir = root.join("bundle");
        let sub_dir = src_dir.join("nested");
        fs::create_dir_all(&sub_dir).unwrap();
        fs::write(root.join("top.txt"), b"top-secret-payload").unwrap();
        fs::write(src_dir.join("a.txt"), b"alpha-content").unwrap();
        fs::write(sub_dir.join("deep.bin"), b"deep-binary-12345").unwrap();

        let sources = vec![
            WidePath::from_os_str(root.join("top.txt").as_os_str()),
            WidePath::from_os_str(src_dir.as_os_str()),
        ];
        let arch_path = root.join(format!("test{}", format.extension()));
        let arch_wp = WidePath::from_os_str(arch_path.as_os_str());

        let ctrl_comp = TransferControl::new(
            if format == ArchiveFormat::Zip {
                WriteVerb::CompressZip
            } else {
                WriteVerb::Compress7z
            },
            root.to_string_lossy().into_owned(),
            arch_wp.to_string_lossy(),
        );
        let (outcomes, _affected, err) =
            compress_to_archive_sta(&sources, &arch_wp, format, &ctrl_comp);
        assert!(err.is_none(), "compress err: {err:?}");
        assert_eq!(outcomes.len(), 3);
        assert!(arch_path.is_file());

        let cancel = Arc::new(AtomicBool::new(false));
        let root_batch = enumerate_archive_dir(&arch_wp, "", &cancel).expect("enum root");
        let mut root_names: Vec<String> = (0..root_batch.entries.len())
            .map(|i| {
                let rec = &root_batch.entries[i];
                let off = rec.name_offset as usize;
                let len = rec.name_len as usize;
                String::from_utf16_lossy(&root_batch.name_arena[off..off + len])
            })
            .collect();
        root_names.sort();
        assert_eq!(root_names, vec!["bundle", "top.txt"]);

        let sub_batch =
            enumerate_archive_dir(&arch_wp, "bundle/nested", &cancel).expect("enum nested");
        assert_eq!(sub_batch.entries.len(), 1);
        let rec = &sub_batch.entries[0];
        let deep_name = String::from_utf16_lossy(
            &sub_batch.name_arena
                [rec.name_offset as usize..rec.name_offset as usize + rec.name_len as usize],
        );
        assert_eq!(deep_name, "deep.bin");
        assert_eq!(rec.size, 17);

        let preview_wp = extract_archive_entry_to_temp(&arch_wp, "bundle/nested/deep.bin")
            .expect("preview extract");
        let preview_bytes = fs::read(preview_wp.to_os_string()).expect("read preview");
        assert_eq!(preview_bytes, b"deep-binary-12345");

        let out_dir = root.join("extracted");
        let out_wp = WidePath::from_os_str(out_dir.as_os_str());
        let ctrl_ext = TransferControl::new(
            WriteVerb::ExtractArchive,
            arch_wp.to_string_lossy(),
            out_wp.to_string_lossy(),
        );
        let (ext_outcomes, _ext_aff, ext_err) =
            extract_archive_sta(&arch_wp, &out_wp, &[], HWND::default(), &ctrl_ext);
        assert!(ext_err.is_none(), "extract err: {ext_err:?}");
        assert_eq!(ext_outcomes.len(), 3);
        assert_eq!(
            fs::read(out_dir.join("top.txt")).unwrap(),
            b"top-secret-payload"
        );
        assert_eq!(
            fs::read(out_dir.join("bundle").join("a.txt")).unwrap(),
            b"alpha-content"
        );
        assert_eq!(
            fs::read(out_dir.join("bundle").join("nested").join("deep.bin")).unwrap(),
            b"deep-binary-12345"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn extract_and_preview_sanitize_trailing_spaces_dots_and_illegal_chars() {
        let root = make_temp_test_dir("lc_zip_trailing_space");
        let arch_path = root.join("google_photos.zip");
        let arch_wp = WidePath::from_os_str(arch_path.as_os_str());

        {
            let file = File::create(&arch_path).unwrap();
            let mut writer = ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            writer
                .start_file("Point Ormond Look out /sub. /photo?.jpg", opts)
                .unwrap();
            writer.write_all(b"photo-bytes-ok").unwrap();
            writer.finish().unwrap();
        }

        let cancel = Arc::new(AtomicBool::new(false));
        let root_batch = enumerate_archive_dir(&arch_wp, "", &cancel).expect("enum root");
        assert_eq!(root_batch.entries.len(), 1);
        let root_name = String::from_utf16_lossy(
            &root_batch.name_arena[root_batch.entries[0].name_offset as usize
                ..root_batch.entries[0].name_offset as usize
                    + root_batch.entries[0].name_len as usize],
        );
        assert_eq!(root_name, "Point Ormond Look out ");

        let nested_batch = enumerate_archive_dir(&arch_wp, "Point Ormond Look out /sub. ", &cancel)
            .expect("enum nested");
        assert_eq!(nested_batch.entries.len(), 1);

        let preview_wp =
            extract_archive_entry_to_temp(&arch_wp, "Point Ormond Look out /sub. /photo?.jpg")
                .expect("preview extract");
        assert_eq!(
            fs::read(preview_wp.to_os_string()).expect("read preview"),
            b"photo-bytes-ok"
        );

        let out_dir = root.join("extracted");
        let out_wp = WidePath::from_os_str(out_dir.as_os_str());
        let ctrl_ext = TransferControl::new(
            WriteVerb::ExtractArchive,
            arch_wp.to_string_lossy(),
            out_wp.to_string_lossy(),
        );
        let (outcomes, _aff, err) =
            extract_archive_sta(&arch_wp, &out_wp, &[], HWND::default(), &ctrl_ext);
        assert!(err.is_none(), "extract err: {err:?}");
        assert_eq!(outcomes.len(), 1);
        let expected_file = out_dir
            .join("Point Ormond Look out")
            .join("sub")
            .join("photo_.jpg");
        assert_eq!(fs::read(expected_file).unwrap(), b"photo-bytes-ok");

        let _ = fs::remove_dir_all(&root);
    }
}
