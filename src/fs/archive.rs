use super::archive_temp::{ArchiveTemp, Stage};
use crate::model::entry::{
    EntryRecord, FILE_ATTR_DIRECTORY, FILE_ATTR_HIDDEN, FILE_ATTR_SYSTEM, RawBatch, StorageLimits,
    compute_ext_offset, is_name_surrogate_reparse,
};
use crate::model::location::WidePath;
use crate::shell::file_ops::{FileIdentity, capture_file_identity};
use crate::shell::ops_sta::{ItemOutcome, ItemStatus};
use crate::shell::transfer::{ConflictResolution, TransferControl, TransferPhase};
use flate2::read::GzDecoder;
use sevenz_rust2::{Archive, ArchiveEntry, ArchiveReader, ArchiveWriter, Password};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, FILETIME, HANDLE, HWND, SYSTEMTIME, WIN32_ERROR,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM,
    FILE_ATTRIBUTE_TAG_INFO, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAGS_AND_ATTRIBUTES, FILE_READ_ATTRIBUTES,
    FileAttributeTagInfo, FileBasicInfo, FileTimeToLocalFileTime, GetFileAttributesW,
    GetFileInformationByHandle, GetFileInformationByHandleEx, INVALID_FILE_ATTRIBUTES,
    MOVE_FILE_FLAGS, MOVEFILE_REPLACE_EXISTING, MoveFileExW, SetFileAttributesW, SetFileTime,
};
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime,
};
use windows::core::PCWSTR;
use zip::result::ZipError;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime as ZipDateTime, ZipArchive, ZipWriter};

const FILE_ATTR_ARCHIVE: u32 = 0x20;
const IO_CHUNK_BYTES: usize = 256 * 1024;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(30);
const WIN_TICKS_PER_SEC: u64 = 10_000_000;
const EPOCH_DIFF_SECS: u64 = 11_644_473_600;
const MAX_TAR_META_BYTES: u64 = 64 * 1024;
/// Left-out items that keep their name in the result. Later ones are still counted.
const MAX_NAMED_OMISSIONS: usize = 1000;
const MAX_MEMBER_LABEL_CHARS: usize = 260;
const HR_E_FAIL: i32 = 0x8000_4005_u32 as i32;
/// A larger member index is not kept, so such an archive is read again on each folder click.
const MAX_INDEX_BYTES: usize = 16 * 1024 * 1024;
/// A file that changed more recently than this could change again without its times moving on
/// (FAT counts in steps of two seconds), so its index is not kept yet.
const MIN_INDEXED_FILE_AGE: Duration = Duration::from_secs(3);
/// TAR data shorter than this is read, not skipped: many short seeks defeat the read-ahead of
/// Windows and are slower than reading straight through.
const MIN_TAR_SEEK_BYTES: u64 = 256 * 1024;
static ARCHIVE_INDEX: ArchiveIndexCache = ArchiveIndexCache::new(MIN_INDEXED_FILE_AGE);
static ARCHIVE_STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArchiveError {
    PasswordRequired,
    WrongPassword,
    Cancelled,
    Other(String),
}

impl fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArchiveError::PasswordRequired => f.write_str("This archive is password-protected."),
            ArchiveError::WrongPassword => f.write_str("Incorrect archive password."),
            ArchiveError::Cancelled => f.write_str("Cancelled."),
            ArchiveError::Other(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ArchiveError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    SevenZ,
    Tar,
    TarGz,
}

impl ArchiveFormat {
    pub fn extension(self) -> &'static str {
        match self {
            ArchiveFormat::Zip => ".zip",
            ArchiveFormat::SevenZ => ".7z",
            ArchiveFormat::Tar => ".tar",
            ArchiveFormat::TarGz => ".tar.gz",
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
    } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        Some(ArchiveFormat::TarGz)
    } else if lower.ends_with(".tar") {
        Some(ArchiveFormat::Tar)
    } else {
        None
    }
}

fn wide_to_extended_path_buf(wp: &WidePath) -> PathBuf {
    let mut ext = wp.to_extended_wide_z();
    if ext.last() == Some(&0) {
        ext.pop();
    }
    PathBuf::from(OsString::from_wide(&ext))
}

pub(super) fn path_to_extended(p: &Path) -> PathBuf {
    wide_to_extended_path_buf(&WidePath::from_os_str(p.as_os_str()))
}

fn apply_file_mtime_ft(file: &File, mtime_ft: u64) {
    if mtime_ft == 0 {
        return;
    }
    let ft = FILETIME {
        dwLowDateTime: mtime_ft as u32,
        dwHighDateTime: (mtime_ft >> 32) as u32,
    };
    let handle = HANDLE(file.as_raw_handle());
    unsafe {
        let _ = SetFileTime(handle, None, None, Some(&ft));
    }
}

fn map_zip_error(err: ZipError, context: &str) -> ArchiveError {
    match err {
        ZipError::InvalidPassword => ArchiveError::WrongPassword,
        ZipError::UnsupportedArchive(msg) if msg == ZipError::PASSWORD_REQUIRED => {
            ArchiveError::PasswordRequired
        }
        other => ArchiveError::Other(format!("{context}: {other}")),
    }
}

fn map_sevenz_error(err: sevenz_rust2::Error, has_password: bool, context: &str) -> ArchiveError {
    match err {
        sevenz_rust2::Error::PasswordRequired => ArchiveError::PasswordRequired,
        sevenz_rust2::Error::MaybeBadPassword(_) => {
            if has_password {
                ArchiveError::WrongPassword
            } else {
                ArchiveError::PasswordRequired
            }
        }
        other => ArchiveError::Other(format!("{context}: {other}")),
    }
}

fn sevenz_password(password: Option<&str>) -> Password {
    match password {
        Some(pw) if !pw.is_empty() => Password::from(pw),
        _ => Password::empty(),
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
/// absolute roots, and control characters.
///
/// Segments come back as the archive spells them. A colon or a reserved device name is legal
/// here, so every segment must pass through `sanitize_windows_fs_segment` before it reaches the
/// disk: that is what stops a colon from opening an alternate data stream.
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
        let has_drive_prefix =
            matches!(seg.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic());
        if (out.is_empty() && has_drive_prefix) || seg.bytes().any(|b| b < 0x20) {
            return None;
        }
        out.push(seg.to_string());
    }
    if out.is_empty() { None } else { Some(out) }
}

/// `./` and similar: the archive root itself, so leaving it out loses nothing.
fn is_archive_root_entry(raw: &str) -> bool {
    raw.split(['/', '\\']).all(|s| s.is_empty() || s == ".")
}

/// Text that names an archive member in a result, safe to show and of bounded length.
fn member_label(raw: &str) -> String {
    if raw.is_empty() {
        return "(unnamed item)".to_string();
    }
    raw.chars()
        .take(MAX_MEMBER_LABEL_CHARS)
        .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
        .collect()
}

fn disk_label(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else {
        s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
    }
}

fn failed_status(err: &io::Error) -> ItemStatus {
    ItemStatus::Failed(match err.raw_os_error() {
        Some(code) if code > 0 => WIN32_ERROR(code as u32).to_hresult().0,
        _ => HR_E_FAIL,
    })
}

/// Records items left out of an archive operation. Every one adds an outcome, so counts stay
/// exact, but only the first `MAX_NAMED_OMISSIONS` carry a name: a hostile archive can hold
/// millions of bad members. The operation summary lists only outcomes that have a name.
#[derive(Default)]
struct OmissionLog {
    named: usize,
}

impl OmissionLog {
    fn push(&mut self, outcomes: &mut Vec<ItemOutcome>, label: String, status: ItemStatus) {
        let source = if self.named < MAX_NAMED_OMISSIONS {
            self.named += 1;
            label
        } else {
            String::new()
        };
        outcomes.push(ItemOutcome {
            source,
            destination: None,
            status,
        });
    }
}

/// What this run did with a member path that a TAR may hold again later.
enum MemberFate {
    Written(PathBuf, Option<FileIdentity>),
    SkippedByUser,
}

/// State shared by all members of one extraction.
#[derive(Default)]
struct ExtractRun {
    policy: Option<ConflictResolution>,
    omitted: OmissionLog,
    written_ids: HashSet<(u32, u32, u32)>,
    written_paths: HashSet<String>,
    /// `tar -r` and `tar -u` append a newer copy of a member, which replaces the older one.
    /// ZIP and 7z have no such rule, so there equal paths are separate files.
    later_copy_wins: bool,
    members: HashMap<String, MemberFate>,
}

impl ExtractRun {
    fn path_key(path: &Path) -> String {
        path.to_string_lossy().to_lowercase()
    }

    fn id_key(id: FileIdentity) -> (u32, u32, u32) {
        (id.volume_serial, id.index_high, id.index_low)
    }

    /// Reports a written member. A later copy that replaced our earlier one is still one file,
    /// so the outcome of the earlier copy stands for both.
    fn record_written(&mut self, outcomes: &mut Vec<ItemOutcome>, member: String, path: &Path) {
        let id = capture_file_identity(&WidePath::from_os_str(path.as_os_str()));
        if let Some(id) = id {
            self.written_ids.insert(Self::id_key(id));
        }
        self.written_paths.insert(Self::path_key(path));
        if self.later_copy_wins {
            let fate = MemberFate::Written(path.to_path_buf(), id);
            if let Some(MemberFate::Written(earlier, _)) = self.members.insert(member.clone(), fate)
                && earlier == path
            {
                return;
            }
        }
        outcomes.push(ItemOutcome {
            source: member,
            destination: Some(path.to_string_lossy().into_owned()),
            status: ItemStatus::Completed,
        });
    }

    fn wrote(&self, path: &Path, id: Option<FileIdentity>) -> bool {
        id.is_some_and(|id| self.written_ids.contains(&Self::id_key(id)))
            || self.written_paths.contains(&Self::path_key(path))
    }

    /// Reports a member whose name cannot be used, if the selection covers it.
    fn omit_unusable_name(
        &mut self,
        outcomes: &mut Vec<ItemOutcome>,
        raw: &str,
        is_dir: bool,
        filters: &[Vec<String>],
    ) {
        if is_dir && is_archive_root_entry(raw) {
            return;
        }
        let segs: Vec<String> = raw
            .split(['/', '\\'])
            .filter(|s| !s.is_empty() && *s != ".")
            .map(str::to_string)
            .collect();
        if member_matches_filters(&segs, filters) {
            self.omitted
                .push(outcomes, member_label(raw), ItemStatus::Skipped);
        }
    }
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
        let ext_src = wide_to_extended_path_buf(&sources[0]);
        let is_dir = fs::symlink_metadata(&ext_src).is_ok_and(|m| m.is_dir());
        let raw_name = if is_dir {
            sources[0].display_name()
        } else {
            ext_src
                .file_stem()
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
    if fs::symlink_metadata(path_to_extended(&first)).is_err() {
        return WidePath::from_os_str(first.as_os_str());
    }
    for n in 2u32..10_000 {
        let cand = parent_pb.join(format!("{base_stem} ({n}){ext}"));
        if fs::symlink_metadata(path_to_extended(&cand)).is_err() {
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
    let raw_stem = archive_stem(archive_path);
    let stem = sanitize_output_stem(if raw_stem.is_empty() {
        "Extracted"
    } else {
        &raw_stem
    });

    let first = parent.join(&stem);
    let first_ext = path_to_extended(&first);
    if !first_ext.exists() || first_ext.is_dir() {
        return WidePath::from_os_str(first.as_os_str());
    }
    for n in 2u32..10_000 {
        let cand = parent.join(format!("{stem} ({n})"));
        let cand_ext = path_to_extended(&cand);
        if !cand_ext.exists() || cand_ext.is_dir() {
            return WidePath::from_os_str(cand.as_os_str());
        }
    }
    WidePath::from_os_str(first.as_os_str())
}

#[derive(Clone)]
struct DirChildItem {
    name: String,
    is_dir: bool,
    attrs_extra: u32,
    size: u64,
    modified_ft: u64,
}

#[derive(Debug)]
pub struct ArchiveListing {
    pub batch: RawBatch,
    #[allow(dead_code)]
    pub truncated: bool,
    #[allow(dead_code)]
    pub peak_intermediate_bytes: usize,
    #[allow(dead_code)]
    pub from_index: bool,
}

/// Identifies one state of an archive file. All values except the path come from one handle.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ArchiveStamp {
    path: WidePath,
    identity: FileIdentity,
    size: u64,
    last_write_ft: u64,
    /// Moves on even when a tool sets the last-write time back. Zero where it is not supported.
    change_ft: u64,
}

impl ArchiveStamp {
    fn of(file: &File, path: &WidePath) -> Option<Self> {
        let handle = HANDLE(file.as_raw_handle());
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        let mut basic = FILE_BASIC_INFO::default();
        unsafe {
            GetFileInformationByHandle(handle, &mut info).ok()?;
            GetFileInformationByHandleEx(
                handle,
                FileBasicInfo,
                &mut basic as *mut _ as *mut _,
                std::mem::size_of::<FILE_BASIC_INFO>() as u32,
            )
            .ok()?;
        }
        Some(Self {
            path: path.clone(),
            identity: FileIdentity {
                volume_serial: info.dwVolumeSerialNumber,
                index_high: info.nFileIndexHigh,
                index_low: info.nFileIndexLow,
            },
            size: (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow),
            last_write_ft: basic.LastWriteTime as u64,
            change_ft: basic.ChangeTime as u64,
        })
    }

    fn is_older_than(&self, min_age: Duration) -> bool {
        let changed_ft = if self.change_ft != 0 {
            self.change_ft
        } else {
            self.last_write_ft
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let now_ft = (now.as_nanos() / 100) as u64 + EPOCH_DIFF_SECS * WIN_TICKS_PER_SEC;
        now_ft
            .checked_sub(changed_ft)
            .is_some_and(|age| u128::from(age) * 100 >= min_age.as_nanos())
    }
}

struct IndexedMember {
    /// End of this member's path in `ArchiveIndex::paths`. It starts where the previous one ends.
    path_end: usize,
    is_dir: bool,
    size: u64,
    modified_ft: u64,
}

/// Every listable member of one archive, in archive order.
struct ArchiveIndex {
    stamp: ArchiveStamp,
    /// Checked member paths, joined with `/`.
    paths: String,
    members: Vec<IndexedMember>,
}

impl ArchiveIndex {
    fn new(stamp: ArchiveStamp) -> Self {
        Self {
            stamp,
            paths: String::new(),
            members: Vec::new(),
        }
    }

    /// Returns false when the index has outgrown `MAX_INDEX_BYTES`.
    fn push(&mut self, segs: &[String], is_dir: bool, size: u64, modified_ft: u64) -> bool {
        for (i, seg) in segs.iter().enumerate() {
            if i > 0 {
                self.paths.push('/');
            }
            self.paths.push_str(seg);
        }
        self.members.push(IndexedMember {
            path_end: self.paths.len(),
            is_dir,
            size,
            modified_ft,
        });
        self.paths.len() + self.members.len() * std::mem::size_of::<IndexedMember>()
            <= MAX_INDEX_BYTES
    }
}

/// Keeps the index of the archive that was read last. The lock is only held to copy or swap the
/// pointer, never while an archive is read.
struct ArchiveIndexCache {
    last: Mutex<Option<Arc<ArchiveIndex>>>,
    min_file_age: Duration,
}

impl ArchiveIndexCache {
    const fn new(min_file_age: Duration) -> Self {
        Self {
            last: Mutex::new(None),
            min_file_age,
        }
    }

    fn get(&self, stamp: &ArchiveStamp) -> Option<Arc<ArchiveIndex>> {
        let last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        last.as_ref().filter(|i| i.stamp == *stamp).cloned()
    }

    fn put(&self, mut index: ArchiveIndex) {
        index.paths.shrink_to_fit();
        index.members.shrink_to_fit();
        let index = Some(Arc::new(index));
        let replaced = std::mem::replace(
            &mut *self.last.lock().unwrap_or_else(PoisonError::into_inner),
            index,
        );
        drop(replaced);
    }
}

/// Collects the direct children of one folder, and the index of the whole archive if wanted.
struct ListingPass<'a> {
    target_segs: &'a [String],
    limits: StorageLimits,
    children: HashMap<String, DirChildItem>,
    approx_bytes: usize,
    truncated: bool,
    index: Option<ArchiveIndex>,
}

impl ListingPass<'_> {
    fn add(
        &mut self,
        segs: &[String],
        is_dir: bool,
        extra_attrs: u32,
        size: u64,
        modified_ft: u64,
    ) {
        if let Some(index) = &mut self.index
            && !index.push(segs, is_dir, size, modified_ft)
        {
            self.index = None;
        }
        self.record(segs, is_dir, extra_attrs, size, modified_ft);
    }

    fn record<S: AsRef<str>>(
        &mut self,
        segs: &[S],
        is_dir: bool,
        extra_attrs: u32,
        size: u64,
        modified_ft: u64,
    ) {
        record_direct_child(
            &mut self.children,
            &mut self.approx_bytes,
            &mut self.truncated,
            self.limits,
            self.target_segs,
            segs,
            is_dir,
            extra_attrs,
            size,
            modified_ft,
        );
    }

    fn list_from_index(
        &mut self,
        index: &ArchiveIndex,
        cancel: &AtomicBool,
    ) -> Result<(), ArchiveError> {
        let mut start = 0;
        let mut segs: Vec<&str> = Vec::new();
        for (i, member) in index.members.iter().enumerate() {
            if (i & 127) == 0 && cancel.load(Ordering::Acquire) {
                return Err(ArchiveError::Cancelled);
            }
            segs.clear();
            segs.extend(index.paths[start..member.path_end].split('/'));
            start = member.path_end;
            self.record(&segs, member.is_dir, 0, member.size, member.modified_ft);
        }
        Ok(())
    }
}

/// A buffered reader whose `seek` keeps the buffer when the target is inside it. `BufReader::seek`
/// always drops it, which costs a disk read for each local header of a ZIP.
struct NearSeekReader<R> {
    inner: BufReader<R>,
    pos: u64,
}

impl<R: Read> NearSeekReader<R> {
    /// `inner` must be at its start.
    fn new(inner: R) -> Self {
        Self {
            inner: BufReader::new(inner),
            pos: 0,
        }
    }
}

impl<R: Read> Read for NearSeekReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl<R: Read + Seek> Seek for NearSeekReader<R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let near = match to {
            SeekFrom::Start(target) => i64::try_from(i128::from(target) - i128::from(self.pos))
                .ok()
                .map(|offset| (offset, target)),
            _ => None,
        };
        if let Some((offset, target)) = near {
            self.inner.seek_relative(offset)?;
            self.pos = target;
        } else {
            self.pos = self.inner.seek(to)?;
        }
        Ok(self.pos)
    }

    fn stream_position(&mut self) -> io::Result<u64> {
        Ok(self.pos)
    }
}

pub fn enumerate_archive_dir(
    archive_path: &WidePath,
    inner_dir: &str,
    cancel: &Arc<AtomicBool>,
) -> Result<RawBatch, String> {
    enumerate_archive_dir_with_password(archive_path, inner_dir, None, cancel)
        .map_err(|e| e.to_string())
}

pub fn enumerate_archive_dir_with_password(
    archive_path: &WidePath,
    inner_dir: &str,
    password: Option<&str>,
    cancel: &Arc<AtomicBool>,
) -> Result<RawBatch, ArchiveError> {
    enumerate_archive_dir_with_limits(
        archive_path,
        inner_dir,
        password,
        StorageLimits::default(),
        cancel,
    )
    .map(|listing| listing.batch)
}

pub fn enumerate_archive_dir_with_limits(
    archive_path: &WidePath,
    inner_dir: &str,
    password: Option<&str>,
    limits: StorageLimits,
    cancel: &Arc<AtomicBool>,
) -> Result<ArchiveListing, ArchiveError> {
    enumerate_archive_dir_with_cache(
        archive_path,
        inner_dir,
        password,
        limits,
        &ARCHIVE_INDEX,
        cancel,
    )
}

fn enumerate_archive_dir_with_cache(
    archive_path: &WidePath,
    inner_dir: &str,
    password: Option<&str>,
    limits: StorageLimits,
    cache: &ArchiveIndexCache,
    cancel: &Arc<AtomicBool>,
) -> Result<ArchiveListing, ArchiveError> {
    let format = is_archive_path(archive_path)
        .ok_or_else(|| ArchiveError::Other("Unsupported archive format.".to_string()))?;
    let target_segs: Vec<String> = normalize_inner_dir(inner_dir)
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();

    let mut pass = ListingPass {
        target_segs: &target_segs,
        limits,
        children: HashMap::new(),
        approx_bytes: 0,
        truncated: false,
        index: None,
    };
    let archive_pb = wide_to_extended_path_buf(archive_path);
    let mut from_index = false;

    if format == ArchiveFormat::SevenZ {
        // Not indexed: only its header is read, and what that shows depends on the password.
        list_sevenz(&archive_pb, password, cancel, &mut pass)?;
    } else {
        let label = match format {
            ArchiveFormat::Zip => "ZIP",
            ArchiveFormat::TarGz => "TAR.GZ",
            _ => "TAR",
        };
        let file = File::open(&archive_pb)
            .map_err(|e| ArchiveError::Other(format!("Failed to open {label} archive: {e}")))?;
        let stamp = ArchiveStamp::of(&file, archive_path);
        if let Some(index) = stamp.as_ref().and_then(|s| cache.get(s)) {
            drop(file);
            from_index = true;
            pass.list_from_index(&index, cancel)?;
        } else {
            pass.index = stamp
                .filter(|s| s.is_older_than(cache.min_file_age))
                .map(ArchiveIndex::new);
            match format {
                ArchiveFormat::Zip => list_zip(&file, cancel, &mut pass)?,
                ArchiveFormat::TarGz => enumerate_tar_stream(
                    GzDecoder::new(BufReader::new(&file)),
                    skip_exact_bytes,
                    cancel,
                    &mut pass,
                )?,
                _ => {
                    let len = file.metadata().map_or(0, |m| m.len());
                    enumerate_tar_stream(
                        BufReader::new(&file),
                        |reader, count| seek_past_bytes(reader, len, count),
                        cancel,
                        &mut pass,
                    )?;
                }
            }
            // Only a complete read of a file that did not change meanwhile gets here and is kept.
            if let Some(index) = pass.index.take()
                && ArchiveStamp::of(&file, archive_path).as_ref() == Some(&index.stamp)
            {
                cache.put(index);
            }
        }
    }

    let ListingPass {
        children,
        approx_bytes,
        mut truncated,
        ..
    } = pass;
    let peak_intermediate_bytes = approx_bytes;
    let cap = children.len().min(limits.max_entries);
    let mut name_arena = Vec::with_capacity(cap.saturating_mul(16).min(limits.max_bytes / 4));
    let mut entries = Vec::with_capacity(cap);
    for item in children.into_values() {
        if entries.len() >= limits.max_entries {
            truncated = true;
            break;
        }
        let name_u16: Vec<u16> = item.name.encode_utf16().collect();
        let Ok(name_len) = u16::try_from(name_u16.len()) else {
            continue;
        };
        let Ok(name_offset) = u32::try_from(name_arena.len()) else {
            truncated = true;
            break;
        };
        let projected_bytes = name_arena
            .len()
            .saturating_add(name_u16.len())
            .saturating_mul(2)
            .saturating_add(
                entries
                    .len()
                    .saturating_add(1)
                    .saturating_mul(std::mem::size_of::<EntryRecord>()),
            );
        if projected_bytes > limits.max_bytes {
            truncated = true;
            break;
        }
        let ext_offset = compute_ext_offset(&name_u16, item.is_dir);
        name_arena.extend_from_slice(&name_u16);
        let base_attr = if item.is_dir {
            FILE_ATTR_DIRECTORY
        } else {
            FILE_ATTR_ARCHIVE
        };
        entries.push(EntryRecord {
            name_offset,
            name_len,
            ext_offset,
            attrs: base_attr | item.attrs_extra,
            reparse_tag: 0,
            size: if item.is_dir { 0 } else { item.size },
            modified_ft: item.modified_ft,
        });
    }

    Ok(ArchiveListing {
        batch: RawBatch {
            name_arena,
            entries,
            created_ft: Vec::new(),
            accessed_ft: Vec::new(),
            recycle_meta: None,
        },
        truncated,
        peak_intermediate_bytes,
        from_index,
    })
}

fn list_zip(
    file: &File,
    cancel: &AtomicBool,
    pass: &mut ListingPass<'_>,
) -> Result<(), ArchiveError> {
    let mut zip = ZipArchive::new(NearSeekReader::new(file))
        .map_err(|e| map_zip_error(e, "Invalid ZIP archive"))?;
    for i in 0..zip.len() {
        if (i & 127) == 0 && cancel.load(Ordering::Acquire) {
            return Err(ArchiveError::Cancelled);
        }
        // `by_index_data` would skip the local header, and with it the error for a damaged one.
        let entry = zip
            .by_index_raw(i)
            .map_err(|e| map_zip_error(e, "Failed to read ZIP entry"))?;
        if let Ok(name) = entry.name()
            && let Some(segs) = sanitize_archive_member_path(&name)
        {
            let mtime_ft = entry.last_modified().map(zip_datetime_to_ft).unwrap_or(0);
            pass.add(&segs, entry.is_dir(), 0, entry.size(), mtime_ft);
        }
    }
    Ok(())
}

fn list_sevenz(
    archive_pb: &Path,
    password: Option<&str>,
    cancel: &AtomicBool,
    pass: &mut ListingPass<'_>,
) -> Result<(), ArchiveError> {
    let has_pw = password.is_some_and(|p| !p.is_empty());
    let pw = sevenz_password(password);
    let archive = Archive::open_with_password(archive_pb, &pw)
        .map_err(|e| map_sevenz_error(e, has_pw, "Failed to open 7z archive"))?;
    for (i, entry) in archive.files.iter().enumerate() {
        if (i & 127) == 0 && cancel.load(Ordering::Acquire) {
            return Err(ArchiveError::Cancelled);
        }
        if entry.is_anti_item {
            continue;
        }
        let mtime_ft = if entry.has_last_modified_date {
            u64::from(entry.last_modified_date)
        } else {
            0
        };
        let extra_attrs = if entry.has_windows_attributes {
            entry.windows_attributes & (FILE_ATTR_HIDDEN | FILE_ATTR_SYSTEM)
        } else {
            0
        };
        if let Some(segs) = sanitize_archive_member_path(entry.name()) {
            pass.add(
                &segs,
                entry.is_directory(),
                extra_attrs,
                entry.size(),
                mtime_ft,
            );
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn record_direct_child<S: AsRef<str>>(
    children: &mut HashMap<String, DirChildItem>,
    approx_bytes: &mut usize,
    truncated: &mut bool,
    limits: StorageLimits,
    prefix: &[String],
    member_segs: &[S],
    member_is_dir: bool,
    member_extra_attrs: u32,
    size: u64,
    modified_ft: u64,
) {
    if member_segs.len() <= prefix.len() {
        return;
    }
    for (p, m) in prefix.iter().zip(member_segs.iter()) {
        if !p.eq_ignore_ascii_case(m.as_ref()) {
            return;
        }
    }
    let child_name = member_segs[prefix.len()].as_ref();
    let is_direct_leaf = member_segs.len() == prefix.len() + 1;
    let is_dir = !is_direct_leaf || member_is_dir;
    let key = child_name.to_ascii_lowercase();
    let attrs_extra = if is_direct_leaf {
        member_extra_attrs
    } else {
        0
    };

    match children.get_mut(&key) {
        Some(existing) => {
            if is_dir && !existing.is_dir {
                existing.is_dir = true;
                existing.size = 0;
            }
            if is_direct_leaf {
                existing.attrs_extra |= attrs_extra;
                if modified_ft > existing.modified_ft {
                    existing.modified_ft = modified_ft;
                }
            }
        }
        None => {
            let entry_bytes = std::mem::size_of::<DirChildItem>()
                .saturating_add(std::mem::size_of::<String>())
                .saturating_add(key.len())
                .saturating_add(child_name.len())
                .saturating_add(32);
            if children.len() >= limits.max_entries
                || approx_bytes.saturating_add(entry_bytes) > limits.max_bytes
            {
                *truncated = true;
                return;
            }
            *approx_bytes = approx_bytes.saturating_add(entry_bytes);
            children.insert(
                key,
                DirChildItem {
                    name: child_name.to_string(),
                    is_dir,
                    attrs_extra,
                    size: if is_dir { 0 } else { size },
                    modified_ft,
                },
            );
        }
    }
}

/// Stops with `ArchiveError::Cancelled` between two reads once `cancel` is set.
struct CancelRead<'a, R> {
    inner: R,
    cancel: &'a AtomicBool,
}

impl<'a, R> CancelRead<'a, R> {
    fn new(inner: R, cancel: &'a AtomicBool) -> Self {
        Self { inner, cancel }
    }
}

impl<R: Read> Read for CancelRead<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(io::Error::other(ArchiveError::Cancelled));
        }
        self.inner.read(buf)
    }
}

impl<R: Seek> Seek for CancelRead<'_, R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.inner.seek(to)
    }
}

/// Copies a member to `out`. What counts for `max_bytes` is the data that really comes out,
/// because the size in the archive can be wrong.
fn copy_member(
    reader: &mut dyn Read,
    out: &mut File,
    max_bytes: u64,
    cancel: &AtomicBool,
) -> io::Result<u64> {
    let mut reader = CancelRead::new(reader, cancel);
    let mut buf = vec![0u8; IO_CHUNK_BYTES];
    let mut total = 0u64;
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => return Ok(total),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        total += n as u64;
        if total > max_bytes {
            return Err(too_large_for_preview(max_bytes));
        }
        // Not an error of the archive, so it must not be taken for a wrong password.
        out.write_all(&buf[..n]).map_err(|e| {
            io::Error::other(ArchiveError::Other(format!(
                "Failed to write the temp file: {e}"
            )))
        })?;
    }
}

fn too_large_for_preview(max_bytes: u64) -> io::Error {
    io::Error::other(ArchiveError::Other(format!(
        "This item is larger than {} MB, too large to preview from an archive. Open or extract it instead.",
        max_bytes / (1024 * 1024)
    )))
}

fn temp_error(e: io::Error) -> ArchiveError {
    member_error(e, "Failed to prepare a temp file")
}

/// The `ArchiveError` inside `e`, or else a new one that starts with `context`.
fn member_error(e: io::Error, context: &str) -> ArchiveError {
    match e.downcast::<ArchiveError>() {
        Ok(inner) => inner,
        Err(e) => ArchiveError::Other(format!("{context}: {e}")),
    }
}

fn zip_read_error(e: io::Error, password: Option<&str>) -> ArchiveError {
    if password.is_some_and(|p| !p.is_empty()) && e.kind() == io::ErrorKind::InvalidData {
        ArchiveError::WrongPassword
    } else {
        member_error(e, "Failed to extract ZIP entry")
    }
}

/// An error that was only caused by the cancellation is reported as such.
fn or_cancelled<T>(
    result: Result<T, ArchiveError>,
    cancel: &AtomicBool,
) -> Result<T, ArchiveError> {
    result.map_err(|e| {
        if cancel.load(Ordering::Acquire) {
            ArchiveError::Cancelled
        } else {
            e
        }
    })
}

/// Largest item that Quick Look reads out of an archive.
const MAX_PREVIEW_BYTES: u64 = 512 * 1024 * 1024;

/// Reads one member into a temp file for Quick Look. `stage` holds the unfinished file, so that
/// the caller decides when it is deleted.
pub fn extract_archive_entry_for_preview(
    temp: &ArchiveTemp,
    archive_path: &WidePath,
    inner_path: &str,
    password: Option<&str>,
    cancel: &AtomicBool,
    stage: &mut Option<Stage>,
) -> Result<WidePath, ArchiveError> {
    let item = TempItem::new(archive_path, inner_path)?;
    let result = item
        .dir(temp, true)
        .and_then(|dir| item.extract_into(temp, &dir, password, MAX_PREVIEW_BYTES, cancel, stage));
    or_cancelled(result, cancel)
}

/// Reads one member into a temp file that is then opened in another program.
pub fn extract_archive_entry_for_open(
    temp: &ArchiveTemp,
    archive_path: &WidePath,
    inner_path: &str,
    password: Option<&str>,
    cancel: &AtomicBool,
) -> Result<WidePath, ArchiveError> {
    let item = TempItem::new(archive_path, inner_path)?;
    let result = item
        .dir(temp, false)
        .and_then(|dir| item.extract_into(temp, &dir, password, u64::MAX, cancel, &mut None));
    or_cancelled(result, cancel)
}

/// A member of an archive in its present state, for which a temp file is reused.
struct TempItem {
    format: ArchiveFormat,
    archive_pb: PathBuf,
    segs: Vec<String>,
    key: u64,
}

impl TempItem {
    fn new(archive_path: &WidePath, inner_path: &str) -> Result<Self, ArchiveError> {
        let format = is_archive_path(archive_path)
            .ok_or_else(|| ArchiveError::Other("Unsupported archive format.".to_string()))?;
        let segs = sanitize_archive_member_path(inner_path)
            .ok_or_else(|| ArchiveError::Other("Invalid archive entry path.".to_string()))?;
        let archive_pb = wide_to_extended_path_buf(archive_path);
        let meta = fs::metadata(&archive_pb)
            .map_err(|e| ArchiveError::Other(format!("Cannot read archive metadata: {e}")))?;
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        // The member path is part of the key because different members can get the same disk name.
        let key = fnv1a_64(&format!(
            "{}|{}|{}|{}",
            archive_path.to_string_lossy().to_ascii_lowercase(),
            meta.len(),
            mtime_ns,
            segs.join("/").to_ascii_lowercase()
        ));
        Ok(Self {
            format,
            archive_pb,
            segs,
            key,
        })
    }

    fn dir(&self, temp: &ArchiveTemp, preview: bool) -> Result<PathBuf, ArchiveError> {
        if preview {
            temp.view_dir(self.key)
        } else {
            temp.open_dir(self.key)
        }
        .map_err(temp_error)
    }

    fn extract_into(
        &self,
        temp: &ArchiveTemp,
        dir: &Path,
        password: Option<&str>,
        max_bytes: u64,
        cancel: &AtomicBool,
        stage: &mut Option<Stage>,
    ) -> Result<WidePath, ArchiveError> {
        let target = dir.join(disk_name(&self.segs));
        if !path_to_extended(&target).is_file() {
            let staged = stage.insert(temp.stage().map_err(temp_error)?);
            extract_single_entry(
                self.format,
                &self.archive_pb,
                &self.segs,
                password,
                cancel,
                &mut |size, reader| {
                    if size > max_bytes {
                        return Err(too_large_for_preview(max_bytes));
                    }
                    copy_member(reader, staged.file()?, max_bytes, cancel).map(|_| ())
                },
            )?;
            if let Some(staged) = stage.take() {
                temp.publish(staged, &target).map_err(temp_error)?;
            }
        }
        Ok(WidePath::from_os_str(target.as_os_str()))
    }
}

fn disk_name(segs: &[String]) -> String {
    sanitize_windows_fs_segment(segs.last().map_or("", String::as_str))
}

/// Extract one or more archive members into a unique, isolated per-copy temp directory
/// so clipboard copies never collide across windows or same-stem archive members.
pub fn extract_archive_entries_for_clipboard(
    temp: &ArchiveTemp,
    archive_path: &WidePath,
    inner_paths: &[String],
    password: Option<&str>,
    cancel: &AtomicBool,
) -> Result<Vec<WidePath>, ArchiveError> {
    let clip_root = temp.new_clip_dir().map_err(temp_error)?;
    let result = extract_entries_into(
        temp,
        &clip_root,
        archive_path,
        inner_paths,
        password,
        cancel,
    );
    if result.is_err() {
        temp.discard(&clip_root);
    }
    or_cancelled(result, cancel)
}

fn extract_entries_into(
    temp: &ArchiveTemp,
    clip_root: &Path,
    archive_path: &WidePath,
    inner_paths: &[String],
    password: Option<&str>,
    cancel: &AtomicBool,
) -> Result<Vec<WidePath>, ArchiveError> {
    let format = is_archive_path(archive_path)
        .ok_or_else(|| ArchiveError::Other("Unsupported archive format.".to_string()))?;
    let archive_pb = wide_to_extended_path_buf(archive_path);
    let mut planned: Vec<(Vec<String>, PathBuf)> = Vec::with_capacity(inner_paths.len());
    let mut used_paths: HashSet<String> = HashSet::with_capacity(inner_paths.len());
    for (i, inner_path) in inner_paths.iter().enumerate() {
        let target_segs = sanitize_archive_member_path(inner_path)
            .ok_or_else(|| ArchiveError::Other("Invalid archive entry path.".to_string()))?;
        // Members of one folder that get the same disk name are numbered, since they are pasted
        // into one folder.
        let wanted: PathBuf = target_segs
            .iter()
            .map(|seg| sanitize_windows_fs_segment(seg))
            .collect();
        let mut unique = wanted.clone();
        let mut n = 2u32;
        while !used_paths.insert(ExtractRun::path_key(&unique)) {
            unique = numbered_sibling(&wanted, n);
            n += 1;
        }
        // A folder for each file, so the depth in the archive does not matter.
        let dir = clip_root.join(i.to_string());
        fs::create_dir(path_to_extended(&dir)).map_err(temp_error)?;
        planned.push((
            target_segs,
            dir.join(unique.file_name().unwrap_or_default()),
        ));
    }
    let save = |target: &Path, reader: &mut dyn Read| -> io::Result<()> {
        let mut stage = temp.stage()?;
        copy_member(reader, stage.file()?, u64::MAX, cancel)?;
        temp.publish(stage, target)
    };

    // Single-pass batch extraction for ZIP, TAR, and TAR.GZ so copying K files never re-parses
    // or re-decompresses the archive K times.
    if planned.len() > 1
        && matches!(
            format,
            ArchiveFormat::Zip | ArchiveFormat::Tar | ArchiveFormat::TarGz
        )
    {
        let mut wanted: HashMap<String, usize> = HashMap::with_capacity(planned.len());
        for (idx, (segs, _)) in planned.iter().enumerate() {
            let key = segs
                .iter()
                .map(|s| s.to_ascii_lowercase())
                .collect::<Vec<_>>()
                .join("/");
            wanted.insert(key, idx);
        }
        let mut extracted_slots: Vec<Option<WidePath>> = vec![None; planned.len()];
        match format {
            ArchiveFormat::Zip => {
                let file = File::open(&archive_pb)
                    .map_err(|e| ArchiveError::Other(format!("Failed to open ZIP archive: {e}")))?;
                let mut zip = ZipArchive::new(BufReader::new(CancelRead::new(file, cancel)))
                    .map_err(|e| map_zip_error(e, "Invalid ZIP archive"))?;
                let mut matched_indices: Vec<(usize, usize)> = Vec::with_capacity(planned.len());
                for i in 0..zip.len() {
                    if let Ok(raw) = zip.by_index_raw(i)
                        && !raw.is_dir()
                        && let Ok(name) = raw.name()
                        && let Some(segs) = sanitize_archive_member_path(&name)
                    {
                        let key = segs
                            .iter()
                            .map(|s| s.to_ascii_lowercase())
                            .collect::<Vec<_>>()
                            .join("/");
                        if let Some(&slot) = wanted.get(&key) {
                            matched_indices.push((i, slot));
                        }
                    }
                }
                for (zip_idx, slot) in matched_indices {
                    let target = &planned[slot].1;
                    let mut entry = match password {
                        Some(pw) if !pw.is_empty() => zip
                            .by_index_decrypt(zip_idx, pw.as_bytes())
                            .map_err(|e| map_zip_error(e, "Failed to open ZIP entry"))?,
                        _ => zip
                            .by_index(zip_idx)
                            .map_err(|e| map_zip_error(e, "Failed to open ZIP entry"))?,
                    };
                    save(target, &mut entry).map_err(|e| zip_read_error(e, password))?;
                    extracted_slots[slot] = Some(WidePath::from_os_str(target.as_os_str()));
                }
            }
            ArchiveFormat::Tar | ArchiveFormat::TarGz => {
                let f = File::open(&archive_pb)
                    .map_err(|e| ArchiveError::Other(format!("Failed to open TAR archive: {e}")))?;
                let mut reader = tar_reader(f, format, cancel);
                let mut remaining = wanted.len();
                while remaining > 0
                    && let Some(hdr) = next_tar_entry(&mut reader)?
                {
                    let slot_opt = if hdr.is_regular {
                        sanitize_archive_member_path(&hdr.name).and_then(|segs| {
                            let key = segs
                                .iter()
                                .map(|s| s.to_ascii_lowercase())
                                .collect::<Vec<_>>()
                                .join("/");
                            wanted.get(&key).copied()
                        })
                    } else {
                        None
                    };
                    if let Some(slot) = slot_opt
                        && extracted_slots[slot].is_none()
                    {
                        let target = &planned[slot].1;
                        save(target, &mut TarMember::new(&mut reader, hdr.size))
                            .map_err(|e| member_error(e, "Failed to extract TAR entry"))?;
                        let pad = tar_padding(hdr.size);
                        if pad > 0 {
                            skip_exact_bytes(&mut reader, pad).map_err(|e| {
                                ArchiveError::Other(format!("Failed reading TAR padding: {e}"))
                            })?;
                        }
                        extracted_slots[slot] = Some(WidePath::from_os_str(target.as_os_str()));
                        remaining = remaining.saturating_sub(1);
                    } else if hdr.size > 0 {
                        skip_exact_bytes(&mut reader, tar_padded_size(hdr.size)?).map_err(|e| {
                            ArchiveError::Other(format!("Failed skipping TAR entry: {e}"))
                        })?;
                    }
                }
            }
            ArchiveFormat::SevenZ => unreachable!(),
        }
        let missing: Vec<String> = planned
            .iter()
            .zip(&extracted_slots)
            .filter(|(_, slot)| slot.is_none())
            .map(|((segs, _), _)| member_label(&segs.join("/")))
            .collect();
        if missing.is_empty() {
            return Ok(extracted_slots.into_iter().flatten().collect());
        }
        const MAX_SHOWN: usize = 5;
        let mut msg = format!(
            "Nothing was copied, because {} of {} selected items could not be found as files in the archive: {}",
            missing.len(),
            planned.len(),
            missing[..missing.len().min(MAX_SHOWN)].join(", ")
        );
        if missing.len() > MAX_SHOWN {
            msg.push_str(&format!(" and {} more", missing.len() - MAX_SHOWN));
        }
        msg.push('.');
        return Err(ArchiveError::Other(msg));
    }

    let mut extracted = Vec::with_capacity(planned.len());
    for (target_segs, target) in planned {
        extract_single_entry(
            format,
            &archive_pb,
            &target_segs,
            password,
            cancel,
            &mut |_, reader| save(&target, reader),
        )
        .map_err(|e| match e {
            ArchiveError::Other(msg) => ArchiveError::Other(format!(
                "Nothing was copied, because of '{}': {msg}",
                member_label(&target_segs.join("/"))
            )),
            other => other,
        })?;
        extracted.push(WidePath::from_os_str(target.as_os_str()));
    }
    Ok(extracted)
}

fn tar_reader<'a>(
    file: File,
    format: ArchiveFormat,
    cancel: &'a AtomicBool,
) -> CancelRead<'a, Box<dyn Read + 'a>> {
    let file = BufReader::new(CancelRead::new(file, cancel));
    let reader: Box<dyn Read> = if format == ArchiveFormat::TarGz {
        Box::new(GzDecoder::new(file))
    } else {
        Box::new(file)
    };
    // Outside the decoder as well: a little input can stand for a lot of data to skip.
    CancelRead::new(reader, cancel)
}

/// The data of a TAR member. TAR has no checksum for it, so only the size in the header can tell
/// that the archive ends too early.
struct TarMember<R> {
    data: io::Take<R>,
}

impl<R: Read> TarMember<R> {
    fn new(reader: R, size: u64) -> Self {
        Self {
            data: reader.take(size),
        }
    }
}

impl<R: Read> Read for TarMember<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.data.read(buf)?;
        if n == 0 && !buf.is_empty() && self.data.limit() > 0 {
            return Err(io::Error::other(ArchiveError::Other(
                "The archive is damaged: it ends in the middle of this item.".to_string(),
            )));
        }
        Ok(n)
    }
}

/// Receives the size of the member according to the archive, and its data.
type MemberSink<'a> = &'a mut dyn FnMut(u64, &mut dyn Read) -> io::Result<()>;

/// Finds one member and passes it to `sink`.
fn extract_single_entry(
    format: ArchiveFormat,
    archive_pb: &Path,
    target_segs: &[String],
    password: Option<&str>,
    cancel: &AtomicBool,
    sink: MemberSink<'_>,
) -> Result<(), ArchiveError> {
    let not_found = || ArchiveError::Other("Archive entry not found.".to_string());
    let file = File::open(archive_pb)
        .map_err(|e| ArchiveError::Other(format!("Failed to open the archive: {e}")))?;
    match format {
        ArchiveFormat::Zip => {
            let mut zip = ZipArchive::new(BufReader::new(CancelRead::new(file, cancel)))
                .map_err(|e| map_zip_error(e, "Invalid ZIP archive"))?;
            let mut found_idx = None;
            for i in 0..zip.len() {
                if let Ok(raw) = zip.by_index_raw(i)
                    && !raw.is_dir()
                    && let Ok(name) = raw.name()
                    && let Some(segs) = sanitize_archive_member_path(&name)
                    && segs_eq_ci(&segs, target_segs)
                {
                    found_idx = Some(i);
                    break;
                }
            }
            let idx = found_idx.ok_or_else(not_found)?;
            let mut entry = match password {
                Some(pw) if !pw.is_empty() => zip
                    .by_index_decrypt(idx, pw.as_bytes())
                    .map_err(|e| map_zip_error(e, "Failed to open ZIP entry"))?,
                _ => zip
                    .by_index(idx)
                    .map_err(|e| map_zip_error(e, "Failed to open ZIP entry"))?,
            };
            sink(entry.size(), &mut entry).map_err(|e| zip_read_error(e, password))
        }
        ArchiveFormat::SevenZ => {
            let has_pw = password.is_some_and(|p| !p.is_empty());
            let mut sz =
                ArchiveReader::new(CancelRead::new(file, cancel), sevenz_password(password))
                    .map_err(|e| map_sevenz_error(e, has_pw, "Failed to open 7z archive"))?;
            let mut outcome = None;
            sz.for_each_entries(|entry, reader| {
                // Returning false only ends the current block, so later blocks still get here.
                if outcome.is_some() {
                    return Ok(false);
                }
                let wanted = !entry.is_directory()
                    && !entry.is_anti_item
                    && sanitize_archive_member_path(entry.name())
                        .is_some_and(|segs| segs_eq_ci(&segs, target_segs));
                if !wanted {
                    // The library would do this itself, but could not be cancelled meanwhile.
                    io::copy(&mut CancelRead::new(reader, cancel), &mut io::sink())?;
                    return Ok(true);
                }
                match sink(entry.size(), reader).map_err(|e| e.downcast::<ArchiveError>()) {
                    Ok(()) => outcome = Some(Ok(())),
                    Err(Ok(ours)) => outcome = Some(Err(ours)),
                    // The library knows whether this can come from a wrong password.
                    Err(Err(e)) => return Err(e.into()),
                }
                Ok(false)
            })
            .map_err(|e| map_sevenz_error(e, has_pw, "Failed reading 7z archive"))?;
            outcome.unwrap_or_else(|| Err(not_found()))
        }
        ArchiveFormat::Tar | ArchiveFormat::TarGz => {
            let mut reader = tar_reader(file, format, cancel);
            while let Some(hdr) = next_tar_entry(&mut reader)? {
                let matched = hdr.is_regular
                    && sanitize_archive_member_path(&hdr.name)
                        .is_some_and(|segs| segs_eq_ci(&segs, target_segs));
                if matched {
                    return sink(hdr.size, &mut TarMember::new(reader, hdr.size))
                        .map_err(|e| member_error(e, "Failed to extract TAR entry"));
                }
                if hdr.size > 0 {
                    skip_exact_bytes(&mut reader, tar_padded_size(hdr.size)?).map_err(|e| {
                        ArchiveError::Other(format!("Failed reading TAR archive: {e}"))
                    })?;
                }
            }
            Err(not_found())
        }
    }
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
    let mut committed = false;
    let (mut outcomes, affected, err) =
        compress_to_archive_inner(sources, dest_archive, format, ctrl, &mut committed);
    if !committed {
        // The staged archive is gone, so nothing written to it may be reported as done.
        outcomes.retain(|o| o.status != ItemStatus::Completed);
        if err.is_some() {
            outcomes.push(ItemOutcome {
                source: dest_archive.to_string_lossy(),
                destination: None,
                status: ItemStatus::Failed(HR_E_FAIL),
            });
        }
    }
    (outcomes, affected, err)
}

fn compress_to_archive_inner(
    sources: &[WidePath],
    dest_archive: &WidePath,
    format: ArchiveFormat,
    ctrl: &TransferControl,
    committed: &mut bool,
) -> (Vec<ItemOutcome>, Vec<WidePath>, Option<String>) {
    let mut outcomes = Vec::new();
    let affected = dest_archive.parent().into_iter().collect::<Vec<_>>();
    let dest_str = dest_archive.to_string_lossy();

    ctrl.update_state(|s| {
        s.phase = TransferPhase::Scanning;
        s.dest_dir = dest_str.clone();
    });

    let mut items = Vec::new();
    let mut omitted = OmissionLog::default();
    let mut total_files = 0u64;
    let mut total_bytes = 0u64;
    for src in sources {
        let (cancelled, _) = ctrl.wait_if_paused_or_cancelled();
        if cancelled {
            ctrl.update_state(|s| s.phase = TransferPhase::Done);
            return (outcomes, affected, None);
        }
        let src_pb = wide_to_extended_path_buf(src);
        let root_name = src.display_name();
        collect_compress_entries(
            &src_pb,
            &root_name,
            ctrl,
            &mut items,
            &mut total_files,
            &mut total_bytes,
            &mut omitted,
            &mut outcomes,
        );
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

    let dest_pb = wide_to_extended_path_buf(dest_archive);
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

    if let Err(e) = check_target_not_symlink_or_dir(&dest_pb) {
        ctrl.update_state(|s| s.phase = TransferPhase::Done);
        return (outcomes, affected, Some(e.to_string()));
    }
    let expected_dst_id = if fs::symlink_metadata(&dest_pb).is_ok() {
        capture_file_identity(&WidePath::from_os_str(dest_pb.as_os_str()))
    } else {
        None
    };

    let stage_parent = dest_pb.parent().unwrap_or_else(|| Path::new("."));
    let stage_base = dest_pb
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive".to_string());
    let (tmp_pb, stage_file) = match create_exclusive_stage_file(stage_parent, &stage_base) {
        Ok(pair) => pair,
        Err(e) => {
            ctrl.update_state(|s| s.phase = TransferPhase::Done);
            return (outcomes, affected, Some(e.to_string()));
        }
    };
    let mut stage_guard = StageGuard::new(tmp_pb);

    let write_res = match format {
        ArchiveFormat::Zip => write_zip_archive(
            stage_file,
            &items,
            ctrl,
            &dest_str,
            &mut omitted,
            &mut outcomes,
        ),
        ArchiveFormat::SevenZ => write_sevenz_archive(
            stage_file,
            &items,
            ctrl,
            &dest_str,
            &mut omitted,
            &mut outcomes,
        ),
        ArchiveFormat::Tar | ArchiveFormat::TarGz => {
            drop(stage_file);
            Err("Creating TAR archives is not supported.".to_string())
        }
    };

    if ctrl.is_cancelled() || write_res.is_err() {
        ctrl.update_state(|s| s.phase = TransferPhase::Done);
        return (outcomes, affected, write_res.err());
    }
    let any_failed = outcomes
        .iter()
        .any(|o| matches!(o.status, ItemStatus::Failed(_)));
    if (any_failed || !items.iter().any(|i| i.is_dir))
        && !outcomes.iter().any(|o| o.status == ItemStatus::Completed)
    {
        ctrl.update_state(|s| s.phase = TransferPhase::Done);
        return (
            outcomes,
            affected,
            Some("None of the items could be added, so no archive was created.".to_string()),
        );
    }

    let commit_res = if let Some(expected_id) = expected_dst_id {
        atomic_replace_existing_file(&stage_guard.path, &dest_pb, expected_id)
    } else {
        move_stage_without_overwrite(&stage_guard.path, &dest_pb).map_err(|e| {
            ArchiveError::Other(format!("Failed to finalize archive '{}': {e}", dest_str))
        })
    };
    if let Err(e) = commit_res {
        ctrl.update_state(|s| s.phase = TransferPhase::Done);
        return (outcomes, affected, Some(e.to_string()));
    }
    stage_guard.disarm();
    *committed = true;

    ctrl.update_state(|s| {
        s.phase = TransferPhase::Done;
        s.files_done = s.files_total;
        s.bytes_done = s.bytes_total;
    });
    (outcomes, affected, None)
}

/// Lists what to compress. An item that cannot be added gets an outcome and the rest goes on.
#[allow(clippy::too_many_arguments)]
fn collect_compress_entries(
    disk_path: &Path,
    archive_name: &str,
    ctrl: &TransferControl,
    out: &mut Vec<PendingCompressEntry>,
    total_files: &mut u64,
    total_bytes: &mut u64,
    omitted: &mut OmissionLog,
    outcomes: &mut Vec<ItemOutcome>,
) {
    let mut stack: Vec<(PathBuf, String)> =
        vec![(disk_path.to_path_buf(), archive_name.to_string())];
    while let Some((cur_path, cur_arch)) = stack.pop() {
        let (cancelled, _) = ctrl.wait_if_paused_or_cancelled();
        if cancelled {
            return;
        }
        let meta = match fs::symlink_metadata(&cur_path) {
            Ok(meta) => meta,
            Err(e) => {
                omitted.push(outcomes, disk_label(&cur_path), failed_status(&e));
                continue;
            }
        };
        // Never traverse symlinks or NTFS directory junctions. Cloud files and other
        // non-link reparse points are read like any file.
        if is_link_or_unknown_reparse(&cur_path, &meta) {
            omitted.push(outcomes, disk_label(&cur_path), ItemStatus::Skipped);
            continue;
        }
        let norm_name = cur_arch.replace('\\', "/");
        let modified = meta.modified().ok();
        if meta.is_dir() {
            out.push(PendingCompressEntry {
                disk_path: cur_path.clone(),
                archive_name: norm_name.clone(),
                is_dir: true,
                size: 0,
                modified,
            });
            let rd = match fs::read_dir(&cur_path) {
                Ok(rd) => rd,
                Err(e) => {
                    omitted.push(outcomes, disk_label(&cur_path), failed_status(&e));
                    continue;
                }
            };
            let mut children = Vec::new();
            for entry_res in rd {
                let entry = match entry_res {
                    Ok(entry) => entry,
                    Err(e) => {
                        omitted.push(outcomes, disk_label(&cur_path), failed_status(&e));
                        break;
                    }
                };
                let child_name = entry.file_name().to_string_lossy().into_owned();
                let child_arch = format!("{norm_name}/{child_name}");
                children.push((entry.path(), child_arch));
                if ctrl.is_cancelled() {
                    return;
                }
            }
            for child in children.into_iter().rev() {
                stack.push(child);
            }
        } else {
            let len = meta.len();
            *total_files += 1;
            *total_bytes = total_bytes.saturating_add(len);
            ctrl.update_state(|s| {
                s.files_total = *total_files;
                s.bytes_total = *total_bytes;
            });
            out.push(PendingCompressEntry {
                disk_path: cur_path,
                archive_name: norm_name,
                is_dir: false,
                size: len,
                modified,
            });
        }
    }
}

/// Drops what an abandoned item left behind the position the archive writer moved back to.
fn truncate_at_position(file: &mut File, item_name: &str) -> Result<(), String> {
    file.stream_position()
        .and_then(|pos| file.set_len(pos))
        .map_err(|e| format!("Failed to remove '{item_name}' again: {e}"))
}

fn write_zip_archive(
    out_file: File,
    items: &[PendingCompressEntry],
    ctrl: &TransferControl,
    dest_str: &str,
    omitted: &mut OmissionLog,
    outcomes: &mut Vec<ItemOutcome>,
) -> Result<(), String> {
    // Shares the file position with the writer, to cut off an item that failed half way.
    let mut out_dup = out_file
        .try_clone()
        .map_err(|e| format!("Failed to create ZIP archive: {e}"))?;
    let mut writer = ZipWriter::new(BufWriter::new(out_file));
    let mut buf = vec![0u8; IO_CHUNK_BYTES];
    let start = Instant::now();
    let mut paused_dur = Duration::ZERO;
    let mut last_publish = Instant::now() - PROGRESS_INTERVAL;
    let mut bytes_done = 0u64;
    let mut files_done = 0u64;

    'items: for item in items {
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
            .last_modified_time(zip_time)
            .large_file(item.size >= 0xFFFF_FFFF);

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
        let bytes_before = bytes_done;
        let mut src = match File::open(&item.disk_path) {
            Ok(src) => src,
            Err(e) => {
                omitted.push(outcomes, disk_label(&item.disk_path), failed_status(&e));
                files_done += 1;
                bytes_done = bytes_before.saturating_add(item.size);
                continue;
            }
        };
        writer
            .start_file(&item.archive_name, opts)
            .map_err(|e| format!("Failed to add file '{}': {e}", item.archive_name))?;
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
            let n = match src.read(&mut buf) {
                Ok(n) => n,
                Err(e) => {
                    // For example a cloud file that could not be downloaded.
                    writer.abort_file().map_err(|ae| {
                        format!("Failed to remove '{}' again: {ae}", item.archive_name)
                    })?;
                    truncate_at_position(&mut out_dup, &item.archive_name)?;
                    omitted.push(outcomes, disk_label(&item.disk_path), failed_status(&e));
                    files_done += 1;
                    bytes_done = bytes_before.saturating_add(item.size);
                    continue 'items;
                }
            };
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
    read_err: &'a mut Option<ItemStatus>,
}

impl Read for ProgressRead<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let (cancelled, wait_dur) = self.ctrl.wait_if_paused_or_cancelled();
        *self.paused_dur += wait_dur;
        if cancelled {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Cancelled"));
        }
        let n = self
            .inner
            .read(buf)
            .inspect_err(|e| *self.read_err = Some(failed_status(e)))?;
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
    out_file: File,
    items: &[PendingCompressEntry],
    ctrl: &TransferControl,
    dest_str: &str,
    omitted: &mut OmissionLog,
    outcomes: &mut Vec<ItemOutcome>,
) -> Result<(), String> {
    // Shares the file position with the writer, to cut off an item that failed half way.
    let mut out_dup = out_file
        .try_clone()
        .map_err(|e| format!("Failed to create 7z archive: {e}"))?;
    let mut writer =
        ArchiveWriter::new(out_file).map_err(|e| format!("Failed to create 7z archive: {e}"))?;
    let start = Instant::now();
    let mut paused_dur = Duration::ZERO;
    let mut last_publish = Instant::now() - PROGRESS_INTERVAL;
    let mut bytes_done = 0u64;
    let mut files_done = 0u64;

    'items: for item in items {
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

        let bytes_before = bytes_done;
        let src = match File::open(&item.disk_path) {
            Ok(src) => src,
            Err(e) => {
                omitted.push(outcomes, disk_label(&item.disk_path), failed_status(&e));
                files_done += 1;
                bytes_done = bytes_before.saturating_add(item.size);
                continue 'items;
            }
        };
        let mut read_err = None;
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
            read_err: &mut read_err,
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
            if let Some(status) = read_err {
                // For example a cloud file that could not be downloaded. The writer has moved
                // back to where this item began, so drop the bytes after that point.
                truncate_at_position(&mut out_dup, &item.archive_name)?;
                omitted.push(outcomes, disk_label(&item.disk_path), status);
                files_done += 1;
                bytes_done = bytes_before.saturating_add(item.size);
                continue 'items;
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

#[cfg(test)]
pub fn extract_archive_sta(
    archive_path: &WidePath,
    dest_dir: &WidePath,
    inner_filter: &[String],
    owner: HWND,
    ctrl: &TransferControl,
) -> (Vec<ItemOutcome>, Vec<WidePath>, Option<String>) {
    let (outcomes, affected, err) =
        extract_archive_sta_with_password(archive_path, dest_dir, inner_filter, None, owner, ctrl);
    (outcomes, affected, err.map(|e| e.to_string()))
}

pub fn extract_archive_sta_with_password(
    archive_path: &WidePath,
    dest_dir: &WidePath,
    inner_filter: &[String],
    password: Option<&str>,
    owner: HWND,
    ctrl: &TransferControl,
) -> (Vec<ItemOutcome>, Vec<WidePath>, Option<ArchiveError>) {
    let mut outcomes = Vec::new();
    let affected = vec![dest_dir.clone()];
    let Some(format) = is_archive_path(archive_path) else {
        ctrl.update_state(|s| s.phase = TransferPhase::Done);
        return (
            outcomes,
            affected,
            Some(ArchiveError::Other(
                "Unsupported archive format.".to_string(),
            )),
        );
    };

    let mut run = ExtractRun::default();
    let mut parsed_filters: Vec<Vec<String>> = Vec::with_capacity(inner_filter.len());
    for raw in inner_filter {
        match sanitize_archive_member_path(raw) {
            Some(segs) => parsed_filters.push(segs),
            None => run
                .omitted
                .push(&mut outcomes, member_label(raw), ItemStatus::Skipped),
        }
    }
    if parsed_filters.is_empty() && !inner_filter.is_empty() {
        // No filter means "everything", which is not what was selected.
        ctrl.update_state(|s| s.phase = TransferPhase::Done);
        return (outcomes, affected, None);
    }
    let common_prefix_len = common_parent_prefix_len(&parsed_filters);

    ctrl.update_state(|s| {
        s.phase = TransferPhase::Scanning;
        s.source_dir = archive_path.to_string_lossy();
        s.dest_dir = dest_dir.to_string_lossy();
    });

    let dest_pb = wide_to_extended_path_buf(dest_dir);
    let dest_existed = dest_pb.exists();
    if let Err(e) = fs::create_dir_all(&dest_pb) {
        ctrl.update_state(|s| s.phase = TransferPhase::Done);
        return (
            outcomes,
            affected,
            Some(ArchiveError::Other(format!(
                "Failed to create destination folder: {e}"
            ))),
        );
    }

    let archive_pb = wide_to_extended_path_buf(archive_path);

    let res = match format {
        ArchiveFormat::Zip => extract_zip_sta(
            &archive_pb,
            &dest_pb,
            &parsed_filters,
            common_prefix_len,
            password,
            owner,
            ctrl,
            &mut run,
            &mut outcomes,
        ),
        ArchiveFormat::SevenZ => extract_sevenz_sta(
            &archive_pb,
            &dest_pb,
            &parsed_filters,
            common_prefix_len,
            password,
            owner,
            ctrl,
            &mut run,
            &mut outcomes,
        ),
        ArchiveFormat::Tar => extract_tar_sta(
            &archive_pb,
            false,
            &dest_pb,
            &parsed_filters,
            common_prefix_len,
            owner,
            ctrl,
            &mut run,
            &mut outcomes,
        ),
        ArchiveFormat::TarGz => extract_tar_sta(
            &archive_pb,
            true,
            &dest_pb,
            &parsed_filters,
            common_prefix_len,
            owner,
            ctrl,
            &mut run,
            &mut outcomes,
        ),
    };

    if matches!(
        res,
        Err(ArchiveError::PasswordRequired | ArchiveError::WrongPassword)
    ) && outcomes.iter().all(|o| o.destination.is_none())
        && !dest_existed
    {
        let _ = fs::remove_dir_all(&dest_pb);
    }
    if matches!(res, Err(ArchiveError::Other(_))) {
        // Without this the summary would call a stopped extraction complete.
        outcomes.push(ItemOutcome {
            source: archive_path.to_string_lossy(),
            destination: None,
            status: ItemStatus::Failed(HR_E_FAIL),
        });
    }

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
    password: Option<&str>,
    owner: HWND,
    ctrl: &TransferControl,
    run: &mut ExtractRun,
    outcomes: &mut Vec<ItemOutcome>,
) -> Result<(), ArchiveError> {
    let file = File::open(archive_pb)
        .map_err(|e| ArchiveError::Other(format!("Failed to open ZIP archive: {e}")))?;
    let mut zip = ZipArchive::new(BufReader::new(file))
        .map_err(|e| map_zip_error(e, "Invalid ZIP archive"))?;

    let mut total_files = 0u64;
    let mut total_bytes = 0u64;
    let mut indices = Vec::new();
    for i in 0..zip.len() {
        if (i & 127) == 0 && ctrl.is_cancelled() {
            return Ok(());
        }
        let raw = zip
            .by_index_raw(i)
            .map_err(|e| map_zip_error(e, "Failed reading ZIP header"))?;
        let Ok(name) = raw.name() else {
            let lossy = String::from_utf8_lossy(raw.name_raw());
            run.omit_unusable_name(outcomes, &lossy, false, filters);
            continue;
        };
        let Some(segs) = sanitize_archive_member_path(&name) else {
            run.omit_unusable_name(outcomes, &name, raw.is_dir(), filters);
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
        if is_blocked_by_existing(dest_pb, &target_pb, is_dir) {
            run.omitted.push(
                outcomes,
                member_label(&segs.join("/")),
                ItemStatus::Failed(ERROR_ALREADY_EXISTS.to_hresult().0),
            );
            if !is_dir {
                files_done += 1;
                bytes_done = bytes_done.saturating_add(size);
            }
            continue;
        }
        if is_dir {
            ensure_contained_dir(dest_pb, &target_pb)?;
            continue;
        }

        let mtime_ft = mtime_opt.map(zip_datetime_to_ft).unwrap_or(0);
        let source_label = segs.join("/");
        let Some(target) = resolve_extract_conflict(
            &target_pb,
            size,
            mtime_ft,
            owner,
            ctrl,
            run,
            outcomes,
            &source_label,
        )?
        else {
            if ctrl.is_cancelled() {
                return Ok(());
            }
            files_done += 1;
            bytes_done = bytes_done.saturating_add(size);
            continue;
        };

        let mut entry = match password {
            Some(pw) if !pw.is_empty() => zip
                .by_index_decrypt(idx, pw.as_bytes())
                .map_err(|e| map_zip_error(e, "Failed to open ZIP entry"))?,
            _ => zip
                .by_index(idx)
                .map_err(|e| map_zip_error(e, "Failed to open ZIP entry"))?,
        };

        let parent = target.final_pb.parent().unwrap_or(dest_pb);
        ensure_contained_dir(dest_pb, parent)?;

        ctrl.update_state(|s| {
            s.current_item = source_label.clone();
            s.current_file_done = 0;
            s.current_file_total = size;
        });

        let stage_base = target
            .final_pb
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "entry".to_string());
        let (stage_pb, mut out) = create_exclusive_stage_file(parent, &stage_base)?;
        let mut stage_guard = StageGuard::new(stage_pb);
        let mut file_done = 0u64;
        loop {
            let (cancelled, wait_dur) = ctrl.wait_if_paused_or_cancelled();
            paused_dur += wait_dur;
            if cancelled {
                drop(out);
                outcomes.push(ItemOutcome {
                    source: source_label,
                    destination: Some(target.final_pb.to_string_lossy().into_owned()),
                    status: ItemStatus::Cancelled,
                });
                return Ok(());
            }
            let n = match entry.read(&mut buf) {
                Ok(n) => n,
                Err(e) => {
                    drop(out);
                    if password.is_some_and(|p| !p.is_empty())
                        && e.kind() == std::io::ErrorKind::InvalidData
                    {
                        return Err(ArchiveError::WrongPassword);
                    }
                    return Err(ArchiveError::Other(format!(
                        "Failed reading ZIP entry: {e}"
                    )));
                }
            };
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n]).map_err(|e| {
                ArchiveError::Other(format!(
                    "Failed writing '{}': {e}",
                    target.final_pb.display()
                ))
            })?;
            file_done = file_done.saturating_add(n as u64);
            bytes_done = bytes_done.saturating_add(n as u64);
            if last_publish.elapsed() >= PROGRESS_INTERVAL {
                last_publish = Instant::now();
                publish_progress(
                    ctrl, files_done, bytes_done, file_done, size, start, paused_dur,
                );
            }
        }
        out.flush().map_err(|e| {
            ArchiveError::Other(format!(
                "Failed flushing '{}': {e}",
                target.final_pb.display()
            ))
        })?;
        apply_file_mtime_ft(&out, mtime_ft);
        drop(out);
        let Some(committed_pb) = commit_staged_extract(
            dest_pb,
            &mut stage_guard,
            &target,
            size,
            mtime_ft,
            owner,
            ctrl,
            run,
            outcomes,
            &source_label,
        )?
        else {
            if ctrl.is_cancelled() {
                return Ok(());
            }
            files_done += 1;
            continue;
        };
        files_done += 1;
        publish_progress(ctrl, files_done, bytes_done, size, size, start, paused_dur);
        run.record_written(outcomes, source_label, &committed_pb);
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn extract_sevenz_sta(
    archive_pb: &Path,
    dest_pb: &Path,
    filters: &[Vec<String>],
    common_prefix_len: usize,
    password: Option<&str>,
    owner: HWND,
    ctrl: &TransferControl,
    run: &mut ExtractRun,
    outcomes: &mut Vec<ItemOutcome>,
) -> Result<(), ArchiveError> {
    let has_pw = password.is_some_and(|p| !p.is_empty());
    let mut sz = ArchiveReader::open(archive_pb, sevenz_password(password))
        .map_err(|e| map_sevenz_error(e, has_pw, "Failed to open 7z archive"))?;

    let mut total_files = 0u64;
    let mut total_bytes = 0u64;
    for entry in &sz.archive().files {
        // An anti-item only says that a file was deleted, so there is nothing to extract.
        if entry.is_anti_item {
            run.omit_unusable_name(outcomes, entry.name(), false, filters);
            continue;
        }
        let Some(segs) = sanitize_archive_member_path(entry.name()) else {
            run.omit_unusable_name(outcomes, entry.name(), entry.is_directory(), filters);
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
    let mut io_err: Option<ArchiveError> = None;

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
        if is_blocked_by_existing(dest_pb, &target_pb, entry.is_directory()) {
            run.omitted.push(
                outcomes,
                member_label(&segs.join("/")),
                ItemStatus::Failed(ERROR_ALREADY_EXISTS.to_hresult().0),
            );
            if !entry.is_directory() {
                files_done += 1;
                bytes_done = bytes_done.saturating_add(entry.size());
            }
            return Ok(true);
        }

        if entry.is_directory() {
            if let Err(e) = ensure_contained_dir(dest_pb, &target_pb) {
                io_err = Some(e);
                return Ok(false);
            }
            return Ok(true);
        }

        let mtime_ft = if entry.has_last_modified_date {
            u64::from(entry.last_modified_date)
        } else {
            0
        };
        let source_label = segs.join("/");
        let target = match resolve_extract_conflict(
            &target_pb,
            entry.size(),
            mtime_ft,
            owner,
            ctrl,
            run,
            outcomes,
            &source_label,
        ) {
            Ok(Some(t)) => t,
            Ok(None) => {
                if ctrl.is_cancelled() {
                    return Ok(false);
                }
                files_done += 1;
                bytes_done = bytes_done.saturating_add(entry.size());
                return Ok(true);
            }
            Err(e) => {
                io_err = Some(e);
                return Ok(false);
            }
        };

        let parent = target.final_pb.parent().unwrap_or(dest_pb);
        if let Err(e) = ensure_contained_dir(dest_pb, parent) {
            io_err = Some(e);
            return Ok(false);
        }

        ctrl.update_state(|s| {
            s.current_item = source_label.clone();
            s.current_file_done = 0;
            s.current_file_total = entry.size();
        });

        let stage_base = target
            .final_pb
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "entry".to_string());
        let (stage_pb, mut out) = match create_exclusive_stage_file(parent, &stage_base) {
            Ok(pair) => pair,
            Err(e) => {
                io_err = Some(e);
                return Ok(false);
            }
        };
        let mut stage_guard = StageGuard::new(stage_pb);

        let mut file_done = 0u64;
        loop {
            let (cancelled, wait_dur) = ctrl.wait_if_paused_or_cancelled();
            paused_dur += wait_dur;
            if cancelled {
                drop(out);
                outcomes.push(ItemOutcome {
                    source: source_label,
                    destination: Some(target.final_pb.to_string_lossy().into_owned()),
                    status: ItemStatus::Cancelled,
                });
                return Ok(false);
            }
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if let Err(e) = out.write_all(&buf[..n]) {
                        drop(out);
                        io_err = Some(ArchiveError::Other(format!(
                            "Failed writing '{}': {e}",
                            target.final_pb.display()
                        )));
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
                    drop(out);
                    io_err = Some(ArchiveError::Other(format!(
                        "Failed decompressing '{}': {e}",
                        entry.name()
                    )));
                    return Ok(false);
                }
            }
        }
        if let Err(e) = out.flush() {
            drop(out);
            io_err = Some(ArchiveError::Other(format!(
                "Failed flushing '{}': {e}",
                target.final_pb.display()
            )));
            return Ok(false);
        }
        apply_file_mtime_ft(&out, mtime_ft);
        drop(out);
        let committed_pb = match commit_staged_extract(
            dest_pb,
            &mut stage_guard,
            &target,
            entry.size(),
            mtime_ft,
            owner,
            ctrl,
            run,
            outcomes,
            &source_label,
        ) {
            Ok(Some(pb)) => pb,
            Ok(None) => {
                if ctrl.is_cancelled() {
                    return Ok(false);
                }
                files_done += 1;
                return Ok(true);
            }
            Err(e) => {
                io_err = Some(e);
                return Ok(false);
            }
        };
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
        run.record_written(outcomes, source_label, &committed_pb);
        Ok(true)
    })
    .map_err(|e| map_sevenz_error(e, has_pw, "Failed reading 7z archive"))?;

    if let Some(err) = io_err {
        return Err(err);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Minimal zero-bloat POSIX ustar / GNU LongName / PAX TAR (+ GZIP) reader
// ---------------------------------------------------------------------------

struct TarEntryHeader {
    name: String,
    is_dir: bool,
    is_regular: bool,
    size: u64,
    mtime_ft: u64,
}

fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<bool> {
    let mut read_total = 0usize;
    while read_total < buf.len() {
        let n = reader.read(&mut buf[read_total..])?;
        if n == 0 {
            if read_total == 0 {
                return Ok(false);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Truncated TAR block",
            ));
        }
        read_total += n;
    }
    Ok(true)
}

fn skip_exact_bytes<R: Read>(reader: &mut R, mut count: u64) -> io::Result<()> {
    let mut sink = [0u8; 8192];
    while count > 0 {
        let want = (count as usize).min(sink.len());
        let n = reader.read(&mut sink[..want])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Truncated TAR payload",
            ));
        }
        count -= n as u64;
    }
    Ok(())
}

fn tar_padding(size: u64) -> u64 {
    let rem = size % 512;
    if rem == 0 { 0 } else { 512 - rem }
}

fn parse_tar_number(field: &[u8]) -> Option<u64> {
    if field.is_empty() {
        return Some(0);
    }
    // GNU base-256 extension (high bit set)
    if (field[0] & 0x80) != 0 {
        let mut val = u64::from(field[0] & 0x7F);
        for &b in &field[1..] {
            val = val.checked_shl(8)?.checked_add(u64::from(b))?;
        }
        return Some(val);
    }
    let s = std::str::from_utf8(field)
        .ok()?
        .trim_matches(|c: char| c == '\0' || c == ' ');
    if s.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(s, 8).ok()
}

fn parse_tar_cstr(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn verify_tar_checksum(block: &[u8; 512]) -> bool {
    let Some(stored) = parse_tar_number(&block[148..156]) else {
        return false;
    };
    let mut unsigned_sum = 0u64;
    let mut signed_sum = 0i64;
    for (i, &b) in block.iter().enumerate() {
        let v = if (148..156).contains(&i) { b' ' } else { b };
        unsigned_sum += u64::from(v);
        signed_sum += i64::from(v as i8);
    }
    stored == unsigned_sum || (signed_sum >= 0 && stored == signed_sum as u64)
}

fn tar_padded_size(size: u64) -> Result<u64, ArchiveError> {
    size.checked_add(tar_padding(size))
        .ok_or_else(|| ArchiveError::Other("Invalid TAR entry size.".to_string()))
}

fn parse_pax_headers(data: &[u8]) -> (Option<String>, Option<u64>) {
    let Ok(text) = std::str::from_utf8(data) else {
        return (None, None);
    };
    let mut path_override = None;
    let mut size_override = None;
    let mut rest = text;
    while !rest.is_empty() {
        let Some(sp) = rest.find(' ') else {
            break;
        };
        let Ok(rec_len) = rest[..sp].parse::<usize>() else {
            break;
        };
        if rec_len <= sp + 1 || rec_len > rest.len() || !rest.is_char_boundary(rec_len) {
            break;
        }
        let kv = &rest[sp + 1..rec_len];
        if let Some(val) = kv.strip_prefix("path=") {
            path_override = Some(val.trim_end_matches('\n').to_string());
        } else if let Some(val) = kv.strip_prefix("size=")
            && let Ok(sz) = val.trim_end_matches('\n').parse::<u64>()
        {
            size_override = Some(sz);
        }
        rest = &rest[rec_len..];
    }
    (path_override, size_override)
}

fn next_tar_entry<R: Read>(reader: &mut R) -> Result<Option<TarEntryHeader>, ArchiveError> {
    let mut block = [0u8; 512];
    let mut long_name_override: Option<String> = None;
    let mut pax_size_override: Option<u64> = None;

    loop {
        let got = read_exact_or_eof(reader, &mut block)
            .map_err(|e| ArchiveError::Other(format!("Failed reading TAR header: {e}")))?;
        if !got {
            return Ok(None);
        }
        if block.iter().all(|&b| b == 0) {
            return Ok(None);
        }
        if !verify_tar_checksum(&block) {
            return Err(ArchiveError::Other(
                "Invalid TAR archive header checksum.".to_string(),
            ));
        }

        let raw_size = parse_tar_number(&block[124..136])
            .ok_or_else(|| ArchiveError::Other("Invalid TAR entry size.".to_string()))?;
        let mtime_secs = parse_tar_number(&block[136..148]).unwrap_or(0);
        let mtime_ft = if mtime_secs > 0 {
            mtime_secs
                .saturating_add(EPOCH_DIFF_SECS)
                .saturating_mul(WIN_TICKS_PER_SEC)
        } else {
            0
        };
        let typeflag = block[156];

        // GNU LongName ('L') or PAX extended header ('x')
        if typeflag == b'L' || typeflag == b'x' {
            if raw_size <= MAX_TAR_META_BYTES {
                let mut meta = vec![0u8; raw_size as usize];
                reader.read_exact(&mut meta).map_err(|e| {
                    ArchiveError::Other(format!("Failed reading TAR metadata: {e}"))
                })?;
                skip_exact_bytes(reader, tar_padding(raw_size))
                    .map_err(|e| ArchiveError::Other(format!("Failed reading TAR padding: {e}")))?;
                if typeflag == b'L' {
                    long_name_override = Some(parse_tar_cstr(&meta));
                } else {
                    let (p, sz) = parse_pax_headers(&meta);
                    if let Some(p) = p {
                        long_name_override = Some(p);
                    }
                    if let Some(sz) = sz {
                        pax_size_override = Some(sz);
                    }
                }
            } else {
                skip_exact_bytes(reader, tar_padded_size(raw_size)?).map_err(|e| {
                    ArchiveError::Other(format!("Failed skipping TAR metadata: {e}"))
                })?;
            }
            continue;
        }

        // Skip PAX global header ('g') or GNU LongLink ('K')
        if typeflag == b'g' || typeflag == b'K' {
            skip_exact_bytes(reader, tar_padded_size(raw_size)?)
                .map_err(|e| ArchiveError::Other(format!("Failed skipping TAR metadata: {e}")))?;
            continue;
        }

        let size = pax_size_override.take().unwrap_or(raw_size);
        let name = if let Some(ov) = long_name_override.take() {
            ov
        } else {
            let base = parse_tar_cstr(&block[0..100]);
            let is_ustar = &block[257..262] == b"ustar";
            let prefix = if is_ustar {
                parse_tar_cstr(&block[345..500])
            } else {
                String::new()
            };
            if prefix.is_empty() {
                base
            } else {
                format!("{prefix}/{base}")
            }
        };

        let is_dir = typeflag == b'5' || name.ends_with('/');
        let is_regular = !is_dir && (typeflag == b'0' || typeflag == 0);
        return Ok(Some(TarEntryHeader {
            name,
            is_dir,
            is_regular,
            size,
            mtime_ft,
        }));
    }
}

/// Like `skip_exact_bytes`, but seeks past large data. `len` is the file length: a seek may pass
/// the end without an error, so a skip that would is read instead, which reports the missing data.
fn seek_past_bytes<R: Read + Seek>(
    reader: &mut BufReader<R>,
    len: u64,
    count: u64,
) -> io::Result<()> {
    if count < MIN_TAR_SEEK_BYTES {
        return skip_exact_bytes(reader, count);
    }
    let end = reader.stream_position()?.checked_add(count);
    match i64::try_from(count) {
        Ok(offset) if end.is_some_and(|end| end <= len) => reader.seek_relative(offset),
        _ => skip_exact_bytes(reader, count),
    }
}

fn enumerate_tar_stream<R: Read>(
    mut reader: R,
    mut skip_data: impl FnMut(&mut R, u64) -> io::Result<()>,
    cancel: &AtomicBool,
    pass: &mut ListingPass<'_>,
) -> Result<(), ArchiveError> {
    let mut i = 0usize;
    while let Some(hdr) = next_tar_entry(&mut reader)? {
        if (i & 127) == 0 && cancel.load(Ordering::Acquire) {
            return Err(ArchiveError::Cancelled);
        }
        i += 1;
        if (hdr.is_dir || hdr.is_regular)
            && let Some(segs) = sanitize_archive_member_path(&hdr.name)
        {
            pass.add(&segs, hdr.is_dir, 0, hdr.size, hdr.mtime_ft);
        }
        if hdr.size > 0 {
            skip_data(&mut reader, tar_padded_size(hdr.size)?)
                .map_err(|e| ArchiveError::Other(format!("Failed reading TAR archive: {e}")))?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn extract_tar_sta(
    archive_pb: &Path,
    gzip: bool,
    dest_pb: &Path,
    filters: &[Vec<String>],
    common_prefix_len: usize,
    owner: HWND,
    ctrl: &TransferControl,
    run: &mut ExtractRun,
    outcomes: &mut Vec<ItemOutcome>,
) -> Result<(), ArchiveError> {
    run.later_copy_wins = true;
    // Pass 1: count total files & bytes for accurate progress
    let mut total_files = 0u64;
    let mut total_bytes = 0u64;
    {
        let f = File::open(archive_pb)
            .map_err(|e| ArchiveError::Other(format!("Failed to open TAR archive: {e}")))?;
        let mut reader: Box<dyn Read> = if gzip {
            Box::new(GzDecoder::new(BufReader::new(f)))
        } else {
            Box::new(BufReader::new(f))
        };
        while let Some(hdr) = next_tar_entry(&mut reader)? {
            if ctrl.is_cancelled() {
                return Ok(());
            }
            match sanitize_archive_member_path(&hdr.name) {
                // Links, devices and other special entries are never created.
                Some(_) if !hdr.is_regular && !hdr.is_dir => {
                    run.omit_unusable_name(outcomes, &hdr.name, false, filters);
                }
                Some(segs) if hdr.is_regular && member_matches_filters(&segs, filters) => {
                    total_files += 1;
                    total_bytes = total_bytes.saturating_add(hdr.size);
                }
                Some(_) => {}
                None => run.omit_unusable_name(outcomes, &hdr.name, hdr.is_dir, filters),
            }
            if hdr.size > 0 {
                skip_exact_bytes(&mut reader, tar_padded_size(hdr.size)?).map_err(|e| {
                    ArchiveError::Other(format!("Failed scanning TAR archive: {e}"))
                })?;
            }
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

    // Pass 2: stream extraction
    let f = File::open(archive_pb)
        .map_err(|e| ArchiveError::Other(format!("Failed to open TAR archive: {e}")))?;
    let mut reader: Box<dyn Read> = if gzip {
        Box::new(GzDecoder::new(BufReader::new(f)))
    } else {
        Box::new(BufReader::new(f))
    };

    let mut buf = vec![0u8; IO_CHUNK_BYTES];
    let start = Instant::now();
    let mut paused_dur = Duration::ZERO;
    let mut last_publish = Instant::now() - PROGRESS_INTERVAL;
    let mut bytes_done = 0u64;
    let mut files_done = 0u64;

    while let Some(hdr) = next_tar_entry(&mut reader)? {
        let (cancelled, wait_dur) = ctrl.wait_if_paused_or_cancelled();
        paused_dur += wait_dur;
        if cancelled {
            return Ok(());
        }

        let Some(segs) = sanitize_archive_member_path(&hdr.name) else {
            if hdr.size > 0 {
                skip_exact_bytes(&mut reader, tar_padded_size(hdr.size)?)
                    .map_err(|e| ArchiveError::Other(format!("Failed skipping TAR entry: {e}")))?;
            }
            continue;
        };
        if !member_matches_filters(&segs, filters) || (!hdr.is_dir && !hdr.is_regular) {
            if hdr.size > 0 {
                skip_exact_bytes(&mut reader, tar_padded_size(hdr.size)?)
                    .map_err(|e| ArchiveError::Other(format!("Failed skipping TAR entry: {e}")))?;
            }
            continue;
        }

        let rel_segs = &segs[common_prefix_len.min(segs.len().saturating_sub(1))..];
        let Some(target_pb) = resolve_rel_path(dest_pb, rel_segs) else {
            if hdr.size > 0 {
                skip_exact_bytes(&mut reader, tar_padded_size(hdr.size)?)
                    .map_err(|e| ArchiveError::Other(format!("Failed skipping TAR entry: {e}")))?;
            }
            continue;
        };
        if is_blocked_by_existing(dest_pb, &target_pb, hdr.is_dir) {
            run.omitted.push(
                outcomes,
                member_label(&segs.join("/")),
                ItemStatus::Failed(ERROR_ALREADY_EXISTS.to_hresult().0),
            );
            if hdr.size > 0 {
                skip_exact_bytes(&mut reader, tar_padded_size(hdr.size)?)
                    .map_err(|e| ArchiveError::Other(format!("Failed skipping TAR entry: {e}")))?;
            }
            if !hdr.is_dir {
                files_done += 1;
                bytes_done = bytes_done.saturating_add(hdr.size);
            }
            continue;
        }

        if hdr.is_dir {
            ensure_contained_dir(dest_pb, &target_pb)?;
            if hdr.size > 0 {
                skip_exact_bytes(&mut reader, tar_padded_size(hdr.size)?).map_err(|e| {
                    ArchiveError::Other(format!("Failed skipping TAR dir data: {e}"))
                })?;
            }
            continue;
        }

        let source_label = segs.join("/");
        let Some(target) = resolve_extract_conflict(
            &target_pb,
            hdr.size,
            hdr.mtime_ft,
            owner,
            ctrl,
            run,
            outcomes,
            &source_label,
        )?
        else {
            if ctrl.is_cancelled() {
                return Ok(());
            }
            if hdr.size > 0 {
                skip_exact_bytes(&mut reader, tar_padded_size(hdr.size)?)
                    .map_err(|e| ArchiveError::Other(format!("Failed skipping TAR entry: {e}")))?;
            }
            files_done += 1;
            bytes_done = bytes_done.saturating_add(hdr.size);
            continue;
        };

        let parent = target.final_pb.parent().unwrap_or(dest_pb);
        ensure_contained_dir(dest_pb, parent)?;

        ctrl.update_state(|s| {
            s.current_item = source_label.clone();
            s.current_file_done = 0;
            s.current_file_total = hdr.size;
        });

        let stage_base = target
            .final_pb
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "entry".to_string());
        let (stage_pb, mut out) = create_exclusive_stage_file(parent, &stage_base)?;
        let mut stage_guard = StageGuard::new(stage_pb);
        let mut remaining = hdr.size;
        let mut file_done = 0u64;
        while remaining > 0 {
            let (cancelled, wait_dur) = ctrl.wait_if_paused_or_cancelled();
            paused_dur += wait_dur;
            if cancelled {
                drop(out);
                outcomes.push(ItemOutcome {
                    source: source_label,
                    destination: Some(target.final_pb.to_string_lossy().into_owned()),
                    status: ItemStatus::Cancelled,
                });
                return Ok(());
            }
            let want = (remaining as usize).min(buf.len());
            let n = reader
                .read(&mut buf[..want])
                .map_err(|e| ArchiveError::Other(format!("Failed reading TAR entry: {e}")))?;
            if n == 0 {
                drop(out);
                return Err(ArchiveError::Other("Truncated TAR entry.".to_string()));
            }
            out.write_all(&buf[..n]).map_err(|e| {
                ArchiveError::Other(format!(
                    "Failed writing '{}': {e}",
                    target.final_pb.display()
                ))
            })?;
            remaining -= n as u64;
            file_done = file_done.saturating_add(n as u64);
            bytes_done = bytes_done.saturating_add(n as u64);
            if last_publish.elapsed() >= PROGRESS_INTERVAL {
                last_publish = Instant::now();
                publish_progress(
                    ctrl, files_done, bytes_done, file_done, hdr.size, start, paused_dur,
                );
            }
        }
        let pad = tar_padding(hdr.size);
        if pad > 0 {
            skip_exact_bytes(&mut reader, pad)
                .map_err(|e| ArchiveError::Other(format!("Failed reading TAR padding: {e}")))?;
        }
        out.flush().map_err(|e| {
            ArchiveError::Other(format!(
                "Failed flushing '{}': {e}",
                target.final_pb.display()
            ))
        })?;
        apply_file_mtime_ft(&out, hdr.mtime_ft);
        drop(out);
        let Some(committed_pb) = commit_staged_extract(
            dest_pb,
            &mut stage_guard,
            &target,
            hdr.size,
            hdr.mtime_ft,
            owner,
            ctrl,
            run,
            outcomes,
            &source_label,
        )?
        else {
            if ctrl.is_cancelled() {
                return Ok(());
            }
            files_done += 1;
            continue;
        };
        files_done += 1;
        publish_progress(
            ctrl, files_done, bytes_done, hdr.size, hdr.size, start, paused_dur,
        );
        run.record_written(outcomes, source_label, &committed_pb);
    }

    Ok(())
}

struct StageGuard {
    path: PathBuf,
    armed: bool,
}

impl StageGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StageGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

struct ExtractTarget {
    final_pb: PathBuf,
    replace_identity: Option<FileIdentity>,
    keep_both: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReparseKind {
    /// Not a reparse point, or one that holds the item's own data: OneDrive, dedup, WOF
    /// compression. An app execution alias is here too, and then fails to open.
    Data,
    /// Stands for another path: symlink, junction, mount point.
    Link,
    /// The tag could not be read, so it may be a link.
    Unknown,
}

fn classify_reparse(attrs: u32, tag: Option<u32>) -> ReparseKind {
    if attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 {
        return ReparseKind::Data;
    }
    match tag {
        Some(tag) if is_name_surrogate_reparse(tag) => ReparseKind::Link,
        Some(tag) if tag != 0 => ReparseKind::Data,
        _ => ReparseKind::Unknown,
    }
}

/// Reads the tag of the reparse point itself. This does not download a cloud file.
fn read_reparse_tag(path: &Path) -> Option<u32> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).0)
        .open(path)
        .ok()?;
    let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileAttributeTagInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    }
    .ok()?;
    Some(info.ReparseTag)
}

fn is_link_or_unknown_reparse(path: &Path, meta: &fs::Metadata) -> bool {
    let attrs = meta.file_attributes();
    let tag = if attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        read_reparse_tag(path)
    } else {
        None
    };
    meta.file_type().is_symlink() || classify_reparse(attrs, tag) != ReparseKind::Data
}

fn ensure_contained_dir(dest_root: &Path, dir: &Path) -> Result<(), ArchiveError> {
    let rel = dir.strip_prefix(dest_root).map_err(|_| {
        ArchiveError::Other(format!(
            "Refusing to extract outside destination '{}'.",
            dest_root.display()
        ))
    })?;
    if !dest_root.exists() {
        fs::create_dir_all(dest_root).map_err(|e| {
            ArchiveError::Other(format!(
                "Failed to create destination folder '{}': {e}",
                dest_root.display()
            ))
        })?;
    }
    let mut cur = dest_root.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                cur.push(seg);
                match fs::symlink_metadata(&cur) {
                    Ok(meta) => {
                        if is_link_or_unknown_reparse(&cur, &meta) {
                            return Err(ArchiveError::Other(format!(
                                "Refusing to traverse symlink or reparse point '{}'.",
                                cur.display()
                            )));
                        }
                        if !meta.is_dir() {
                            return Err(ArchiveError::Other(format!(
                                "Path component '{}' is not a directory.",
                                cur.display()
                            )));
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => match fs::create_dir(&cur) {
                        Ok(()) => {}
                        Err(ce) if ce.kind() == io::ErrorKind::AlreadyExists => {
                            let meta = fs::symlink_metadata(&cur).map_err(|me| {
                                ArchiveError::Other(format!(
                                    "Failed to inspect folder '{}': {me}",
                                    cur.display()
                                ))
                            })?;
                            if is_link_or_unknown_reparse(&cur, &meta) || !meta.is_dir() {
                                return Err(ArchiveError::Other(format!(
                                    "Refusing to traverse non-directory or reparse point '{}'.",
                                    cur.display()
                                )));
                            }
                        }
                        Err(ce) => {
                            return Err(ArchiveError::Other(format!(
                                "Failed to create folder '{}': {ce}",
                                cur.display()
                            )));
                        }
                    },
                    Err(e) => {
                        return Err(ArchiveError::Other(format!(
                            "Failed to inspect folder '{}': {e}",
                            cur.display()
                        )));
                    }
                }
            }
            Component::CurDir => {}
            _ => {
                return Err(ArchiveError::Other(format!(
                    "Refusing invalid path component in '{}'.",
                    dir.display()
                )));
            }
        }
    }
    Ok(())
}

/// True if a file stands where the member needs a folder, or the other way round. Links do not
/// count: the checks that refuse to follow them must see them.
fn is_blocked_by_existing(dest_root: &Path, target: &Path, member_is_dir: bool) -> bool {
    let is_dir_at = |p: &Path| {
        let attrs = fs::symlink_metadata(p).ok()?.file_attributes();
        (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0).then_some(attrs & FILE_ATTR_DIRECTORY != 0)
    };
    if is_dir_at(target).is_some_and(|is_dir| is_dir != member_is_dir) {
        return true;
    }
    target
        .ancestors()
        .skip(1)
        .take_while(|p| *p != dest_root)
        .find_map(is_dir_at)
        == Some(false)
}

fn check_target_not_symlink_or_dir(target_pb: &Path) -> Result<(), ArchiveError> {
    match fs::symlink_metadata(target_pb) {
        Ok(meta) => {
            if is_link_or_unknown_reparse(target_pb, &meta) {
                return Err(ArchiveError::Other(format!(
                    "Refusing to overwrite symlink or reparse point '{}'.",
                    target_pb.display()
                )));
            }
            if meta.is_dir() {
                return Err(ArchiveError::Other(format!(
                    "Cannot overwrite directory '{}' with a file.",
                    target_pb.display()
                )));
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(ArchiveError::Other(format!(
            "Failed to inspect destination '{}': {e}",
            target_pb.display()
        ))),
    }
}

fn create_exclusive_stage_file(
    parent: &Path,
    base_name: &str,
) -> Result<(PathBuf, File), ArchiveError> {
    let pid = std::process::id();
    let short_base: String = base_name.chars().take(48).collect();
    for _ in 0..64 {
        let seq = ARCHIVE_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let stage_pb = parent.join(format!(".{short_base}.lctmp.{pid}.{seq}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stage_pb)
        {
            Ok(f) => return Ok((stage_pb, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(ArchiveError::Other(format!(
                    "Failed to create staging file '{}': {e}",
                    stage_pb.display()
                )));
            }
        }
    }
    Err(ArchiveError::Other(format!(
        "Could not allocate unique staging file in '{}'.",
        parent.display()
    )))
}

fn path_to_extended_wide_z(pb: &Path) -> Vec<u16> {
    WidePath::from_os_str(pb.as_os_str()).to_extended_wide_z()
}

fn is_already_exists_win32(err: &windows::core::Error) -> bool {
    let we = WIN32_ERROR((err.code().0 as u32) & 0xFFFF);
    we == ERROR_ALREADY_EXISTS || we == ERROR_FILE_EXISTS
}

pub(super) fn move_stage_without_overwrite(
    stage_pb: &Path,
    final_pb: &Path,
) -> windows::core::Result<()> {
    let stage_ext = path_to_extended_wide_z(stage_pb);
    let final_ext = path_to_extended_wide_z(final_pb);
    unsafe {
        MoveFileExW(
            PCWSTR(stage_ext.as_ptr()),
            PCWSTR(final_ext.as_ptr()),
            MOVE_FILE_FLAGS(0),
        )
    }
}

fn atomic_replace_existing_file(
    stage_pb: &Path,
    final_pb: &Path,
    expected_id: FileIdentity,
) -> Result<(), ArchiveError> {
    check_target_not_symlink_or_dir(final_pb)?;
    let final_wp = WidePath::from_os_str(final_pb.as_os_str());
    let current_id = capture_file_identity(&final_wp);
    if current_id != Some(expected_id) {
        return Err(ArchiveError::Other(format!(
            "Destination '{}' changed before replacement could complete.",
            final_pb.display()
        )));
    }
    let stage_ext = path_to_extended_wide_z(stage_pb);
    let final_ext = path_to_extended_wide_z(final_pb);
    let tgt_attrs = unsafe { GetFileAttributesW(PCWSTR(final_ext.as_ptr())) };
    let mask = FILE_ATTRIBUTE_READONLY.0 | FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0;
    let cleared = tgt_attrs != INVALID_FILE_ATTRIBUTES && (tgt_attrs & mask) != 0;
    if cleared {
        unsafe {
            let _ = SetFileAttributesW(
                PCWSTR(final_ext.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES((tgt_attrs & !mask) | FILE_ATTRIBUTE_NORMAL.0),
            );
        }
    }
    if let Err(e) = unsafe {
        MoveFileExW(
            PCWSTR(stage_ext.as_ptr()),
            PCWSTR(final_ext.as_ptr()),
            MOVEFILE_REPLACE_EXISTING,
        )
    } {
        if cleared {
            unsafe {
                let _ = SetFileAttributesW(
                    PCWSTR(final_ext.as_ptr()),
                    FILE_FLAGS_AND_ATTRIBUTES(tgt_attrs),
                );
            }
        }
        return Err(ArchiveError::Other(format!(
            "Failed to replace '{}': {e}",
            final_pb.display()
        )));
    }
    Ok(())
}

fn move_stage_keep_both(stage_pb: &Path, target_pb: &Path) -> Result<PathBuf, ArchiveError> {
    let mut candidate = unique_extract_file_path(target_pb);
    for attempt in 0..64 {
        if attempt > 0 {
            candidate = unique_extract_file_path(target_pb);
        }
        match move_stage_without_overwrite(stage_pb, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if is_already_exists_win32(&e) => continue,
            Err(e) => {
                return Err(ArchiveError::Other(format!(
                    "Failed to commit '{}': {e}",
                    candidate.display()
                )));
            }
        }
    }
    Err(ArchiveError::Other(format!(
        "Could not find unique filename for '{}'.",
        target_pb.display()
    )))
}

#[allow(clippy::too_many_arguments)]
fn commit_staged_extract(
    dest_root: &Path,
    stage_guard: &mut StageGuard,
    target: &ExtractTarget,
    src_size: u64,
    src_mtime_ft: u64,
    owner: HWND,
    ctrl: &TransferControl,
    run: &mut ExtractRun,
    outcomes: &mut Vec<ItemOutcome>,
    source_label: &str,
) -> Result<Option<PathBuf>, ArchiveError> {
    let parent = target.final_pb.parent().unwrap_or(dest_root);
    ensure_contained_dir(dest_root, parent)?;
    check_target_not_symlink_or_dir(&target.final_pb)?;

    if let Some(expected_id) = target.replace_identity {
        atomic_replace_existing_file(&stage_guard.path, &target.final_pb, expected_id)?;
        stage_guard.disarm();
        return Ok(Some(target.final_pb.clone()));
    }

    match move_stage_without_overwrite(&stage_guard.path, &target.final_pb) {
        Ok(()) => {
            stage_guard.disarm();
            Ok(Some(target.final_pb.clone()))
        }
        Err(e) if is_already_exists_win32(&e) => {
            if target.keep_both {
                let final_unique = move_stage_keep_both(&stage_guard.path, &target.final_pb)?;
                stage_guard.disarm();
                return Ok(Some(final_unique));
            }
            let Some(late_target) = resolve_extract_conflict(
                &target.final_pb,
                src_size,
                src_mtime_ft,
                owner,
                ctrl,
                run,
                outcomes,
                source_label,
            )?
            else {
                return Ok(None);
            };
            if let Some(late_id) = late_target.replace_identity {
                atomic_replace_existing_file(&stage_guard.path, &late_target.final_pb, late_id)?;
                stage_guard.disarm();
                Ok(Some(late_target.final_pb))
            } else if late_target.keep_both {
                let final_unique = move_stage_keep_both(&stage_guard.path, &target.final_pb)?;
                stage_guard.disarm();
                Ok(Some(final_unique))
            } else {
                move_stage_without_overwrite(&stage_guard.path, &late_target.final_pb).map_err(
                    |me| {
                        ArchiveError::Other(format!(
                            "Failed to commit '{}': {me}",
                            late_target.final_pb.display()
                        ))
                    },
                )?;
                stage_guard.disarm();
                Ok(Some(late_target.final_pb))
            }
        }
        Err(e) => Err(ArchiveError::Other(format!(
            "Failed to commit '{}': {e}",
            target.final_pb.display()
        ))),
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_extract_conflict(
    target_pb: &Path,
    src_size: u64,
    src_mtime_ft: u64,
    owner: HWND,
    ctrl: &TransferControl,
    run: &mut ExtractRun,
    outcomes: &mut Vec<ItemOutcome>,
    source_label: &str,
) -> Result<Option<ExtractTarget>, ArchiveError> {
    match run.members.get(source_label) {
        Some(MemberFate::SkippedByUser) => return Ok(None),
        Some(MemberFate::Written(path, Some(id)))
            if capture_file_identity(&WidePath::from_os_str(path.as_os_str())) == Some(*id) =>
        {
            return Ok(Some(ExtractTarget {
                final_pb: path.clone(),
                replace_identity: Some(*id),
                keep_both: false,
            }));
        }
        // First copy, or the file is no longer the one this run wrote.
        _ => {}
    }
    let meta = match fs::symlink_metadata(target_pb) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(Some(ExtractTarget {
                final_pb: target_pb.to_path_buf(),
                replace_identity: None,
                keep_both: false,
            }));
        }
        Err(e) => {
            return Err(ArchiveError::Other(format!(
                "Failed to inspect '{}': {e}",
                target_pb.display()
            )));
        }
    };
    if is_link_or_unknown_reparse(target_pb, &meta) {
        return Err(ArchiveError::Other(format!(
            "Refusing to overwrite symlink or reparse point '{}'.",
            target_pb.display()
        )));
    }
    if meta.is_dir() {
        return Err(ArchiveError::Other(format!(
            "Cannot overwrite directory '{}' with a file.",
            target_pb.display()
        )));
    }

    let existing_id = capture_file_identity(&WidePath::from_os_str(target_pb.as_os_str()));

    // Another member of this archive has the same disk name. Keep both, whatever was chosen for
    // files that were there before.
    if run.wrote(target_pb, existing_id) {
        return Ok(Some(ExtractTarget {
            final_pb: unique_extract_file_path(target_pb),
            replace_identity: None,
            keep_both: true,
        }));
    }

    let resolution = if let Some(p) = run.policy {
        p
    } else {
        let dst_mtime_ft = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| (d.as_secs() + EPOCH_DIFF_SECS) * WIN_TICKS_PER_SEC)
            .unwrap_or(0);
        let prompt = crate::shell::transfer::ConflictPrompt {
            file_name: target_pb
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
            dst_path: target_pb.to_string_lossy().into_owned(),
            src_size,
            dst_size: meta.len(),
            src_modified_ft: src_mtime_ft,
            dst_modified_ft: dst_mtime_ft,
            is_folder_merge: false,
        };
        let dec = ctrl.ask_conflict(prompt, owner);
        if dec.apply_all && dec.resolution != ConflictResolution::Cancel {
            run.policy = Some(dec.resolution);
        }
        dec.resolution
    };

    match resolution {
        ConflictResolution::Replace => {
            let id = existing_id.ok_or_else(|| {
                ArchiveError::Other(format!(
                    "Could not verify identity of destination '{}'.",
                    target_pb.display()
                ))
            })?;
            Ok(Some(ExtractTarget {
                final_pb: target_pb.to_path_buf(),
                replace_identity: Some(id),
                keep_both: false,
            }))
        }
        ConflictResolution::Skip => {
            if run.later_copy_wins {
                run.members
                    .insert(source_label.to_string(), MemberFate::SkippedByUser);
            }
            outcomes.push(ItemOutcome {
                source: source_label.to_string(),
                destination: Some(target_pb.to_string_lossy().into_owned()),
                status: ItemStatus::Skipped,
            });
            Ok(None)
        }
        ConflictResolution::KeepBoth => Ok(Some(ExtractTarget {
            final_pb: unique_extract_file_path(target_pb),
            replace_identity: None,
            keep_both: true,
        })),
        ConflictResolution::Cancel => {
            ctrl.request_cancel();
            outcomes.push(ItemOutcome {
                source: source_label.to_string(),
                destination: Some(target_pb.to_string_lossy().into_owned()),
                status: ItemStatus::Cancelled,
            });
            Ok(None)
        }
    }
}

fn numbered_sibling(path: &Path, n: u32) -> PathBuf {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let ext = path
        .extension()
        .map(|s| format!(".{}", s.to_string_lossy()))
        .unwrap_or_default();
    path.with_file_name(format!("{stem} ({n}){ext}"))
}

fn unique_extract_file_path(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    for n in 2u32..10_000 {
        let cand = numbered_sibling(path, n);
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
    let name = archive_path.display_name();
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".tar.gz") && name.len() > 7 {
        return name[..name.len() - 7].to_string();
    }
    let pb = PathBuf::from(archive_path.to_os_string());
    pb.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or(name)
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
        assert!(sanitize_archive_member_path("C:evil.txt").is_none());
        assert!(sanitize_archive_member_path("./c:/evil.txt").is_none());
        assert!(sanitize_archive_member_path(r"\\?\C:\evil.txt").is_none());
        // Reserved names and colons are kept here and renamed when they reach the disk.
        for (raw, disk) in [
            ("sub/CON.txt", r"D:\out\sub\_CON.txt"),
            ("nul", r"D:\out\_nul"),
            ("a.txt:stream", r"D:\out\a.txt_stream"),
            ("a.txt::$DATA", r"D:\out\a.txt__$DATA"),
            ("sub/C:/x", r"D:\out\sub\C_\x"),
            ("sub/.. /x", r"D:\out\sub\_\x"),
        ] {
            let segs = sanitize_archive_member_path(raw).unwrap();
            assert_eq!(segs.join("/"), raw);
            assert_eq!(
                resolve_rel_path(Path::new(r"D:\out"), &segs),
                Some(PathBuf::from(disk))
            );
        }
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

        let preview_wp =
            read_out(&root, &arch_wp, "bundle/nested/deep.bin").expect("preview extract");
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

        let preview_wp = read_out(&root, &arch_wp, "Point Ormond Look out /sub. /photo?.jpg")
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

    fn build_ustar_bytes(entries: &[(&str, bool, &[u8], u64)]) -> Vec<u8> {
        let mut out = Vec::new();
        for &(name, is_dir, data, mtime_secs) in entries {
            let mut hdr = [0u8; 512];
            let name_bytes = name.as_bytes();
            hdr[..name_bytes.len()].copy_from_slice(name_bytes);
            hdr[100..108].copy_from_slice(b"0000755\0");
            hdr[108..116].copy_from_slice(b"0000000\0");
            hdr[116..124].copy_from_slice(b"0000000\0");
            let size_oct = format!("{:011o}\0", if is_dir { 0 } else { data.len() });
            hdr[124..136].copy_from_slice(size_oct.as_bytes());
            let mtime_oct = format!("{:011o}\0", mtime_secs);
            hdr[136..148].copy_from_slice(mtime_oct.as_bytes());
            hdr[148..156].copy_from_slice(b"        ");
            hdr[156] = if is_dir { b'5' } else { b'0' };
            hdr[257..263].copy_from_slice(b"ustar\0");
            hdr[263..265].copy_from_slice(b"00");
            let csum: u64 = hdr.iter().map(|&b| u64::from(b)).sum();
            let csum_oct = format!("{csum:06o}\0 ");
            hdr[148..156].copy_from_slice(csum_oct.as_bytes());
            out.extend_from_slice(&hdr);
            if !is_dir && !data.is_empty() {
                out.extend_from_slice(data);
                let pad = tar_padding(data.len() as u64) as usize;
                out.extend(std::iter::repeat_n(0u8, pad));
            }
        }
        out.extend(std::iter::repeat_n(0u8, 1024));
        out
    }

    #[test]
    fn tar_and_tar_gz_enumerate_preview_extract_and_preserve_mtime() {
        let root = make_temp_test_dir("lc_tar_rt");
        let fixed_mtime = 1_700_000_000u64; // 2023-11-14T22:13:20Z
        let tar_bytes = build_ustar_bytes(&[
            ("pkg/", true, &[], fixed_mtime),
            ("pkg/hello.txt", false, b"hello-tar-world", fixed_mtime),
            ("top.md", false, b"top-readme", fixed_mtime),
        ]);

        let tar_path = root.join("sample.tar");
        fs::write(&tar_path, &tar_bytes).unwrap();
        let tgz_path = root.join("sample.tar.gz");
        {
            let f = File::create(&tgz_path).unwrap();
            let mut enc = flate2::write::GzEncoder::new(f, flate2::Compression::default());
            enc.write_all(&tar_bytes).unwrap();
            enc.finish().unwrap();
        }

        assert_eq!(
            is_archive_path(&WidePath::from_os_str(tar_path.as_os_str())),
            Some(ArchiveFormat::Tar)
        );
        assert_eq!(
            is_archive_path(&WidePath::from_os_str(tgz_path.as_os_str())),
            Some(ArchiveFormat::TarGz)
        );
        assert_eq!(
            archive_stem(&WidePath::from_os_str(tgz_path.as_os_str())),
            "sample"
        );

        for (label, arch_path) in [("tar", &tar_path), ("tgz", &tgz_path)] {
            let arch_wp = WidePath::from_os_str(arch_path.as_os_str());
            let cancel = Arc::new(AtomicBool::new(false));
            let batch = enumerate_archive_dir(&arch_wp, "", &cancel).expect(label);
            let mut names: Vec<String> = (0..batch.entries.len())
                .map(|i| {
                    let r = &batch.entries[i];
                    String::from_utf16_lossy(
                        &batch.name_arena
                            [r.name_offset as usize..r.name_offset as usize + r.name_len as usize],
                    )
                })
                .collect();
            names.sort();
            assert_eq!(names, vec!["pkg", "top.md"]);

            let preview = read_out(&root, &arch_wp, "pkg/hello.txt").expect(label);
            assert_eq!(
                fs::read(preview.to_os_string()).unwrap(),
                b"hello-tar-world"
            );

            let out_dir = root.join(format!("out_{label}"));
            let out_wp = WidePath::from_os_str(out_dir.as_os_str());
            let ctrl = TransferControl::new(
                WriteVerb::ExtractArchive,
                arch_wp.to_string_lossy(),
                out_wp.to_string_lossy(),
            );
            let (outcomes, _, err) =
                extract_archive_sta(&arch_wp, &out_wp, &[], HWND::default(), &ctrl);
            assert!(err.is_none(), "{label} extract err: {err:?}");
            assert_eq!(outcomes.len(), 2);
            let extracted_file = out_dir.join("pkg").join("hello.txt");
            assert_eq!(fs::read(&extracted_file).unwrap(), b"hello-tar-world");

            let got_secs = fs::metadata(&extracted_file)
                .unwrap()
                .modified()
                .unwrap()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs();
            assert_eq!(got_secs, fixed_mtime);
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn extract_encrypted_zip_handles_missing_wrong_and_valid_password() {
        let root = std::env::temp_dir().join(format!(
            "lc-archive-pw-extract-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let arch_path = root.join("secret.zip");
        {
            let f = File::create(&arch_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .with_aes_encryption(zip::AesMode::Aes256, "s3cr3t");
            zw.start_file("folder/key.txt", opts).unwrap();
            use std::io::Write;
            zw.write_all(b"api-key-value-123").unwrap();
            zw.finish().unwrap();
        }

        let arch_wp = WidePath::from_os_str(arch_path.as_os_str());
        let out_dir = root.join("extracted");
        let out_wp = WidePath::from_os_str(out_dir.as_os_str());
        let mk_ctrl = || {
            TransferControl::new(
                WriteVerb::ExtractArchive,
                arch_wp.to_string_lossy(),
                out_wp.to_string_lossy(),
            )
        };

        let (_, _, err_missing) = extract_archive_sta_with_password(
            &arch_wp,
            &out_wp,
            &[],
            None,
            HWND::default(),
            &mk_ctrl(),
        );
        assert_eq!(err_missing, Some(ArchiveError::PasswordRequired));
        assert!(
            !out_dir.exists(),
            "empty destination folder should be cleaned up when password is required"
        );

        let (_, _, err_wrong) = extract_archive_sta_with_password(
            &arch_wp,
            &out_wp,
            &[],
            Some("wrong"),
            HWND::default(),
            &mk_ctrl(),
        );
        assert_eq!(err_wrong, Some(ArchiveError::WrongPassword));
        assert!(!out_dir.join("folder").join("key.txt").exists());

        let (outcomes, _, err_ok) = extract_archive_sta_with_password(
            &arch_wp,
            &out_wp,
            &[],
            Some("s3cr3t"),
            HWND::default(),
            &mk_ctrl(),
        );
        assert_eq!(err_ok, None);
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].status, ItemStatus::Completed);
        assert_eq!(
            fs::read(out_dir.join("folder").join("key.txt")).unwrap(),
            b"api-key-value-123"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn zip_checksum_failure_after_replace_preserves_existing_file() {
        let root = std::env::temp_dir().join(format!(
            "lc-archive-crc-replace-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let arch_path = root.join("bad_crc.zip");
        let marker = b"PAYLOAD_MARKER_BYTES_1234567890";
        {
            let f = File::create(&arch_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            zw.start_file("important.txt", opts).unwrap();
            zw.write_all(marker).unwrap();
            zw.finish().unwrap();
        }
        // Corrupt the stored payload bytes in the ZIP so CRC32 fails on read.
        let mut raw_zip = fs::read(&arch_path).unwrap();
        let pos = raw_zip
            .windows(marker.len())
            .position(|w| w == marker)
            .expect("marker in stored zip");
        raw_zip[pos] ^= 0xFF;
        fs::write(&arch_path, &raw_zip).unwrap();

        let out_dir = root.join("out");
        fs::create_dir_all(&out_dir).unwrap();
        let existing = out_dir.join("important.txt");
        fs::write(&existing, b"original-precious-data").unwrap();

        let ctrl = TransferControl::new(
            WriteVerb::ExtractArchive,
            arch_path.to_string_lossy().into_owned(),
            out_dir.to_string_lossy().into_owned(),
        );
        let mut outcomes = Vec::new();
        let mut run = ExtractRun {
            policy: Some(ConflictResolution::Replace),
            ..Default::default()
        };
        let res = extract_zip_sta(
            &arch_path,
            &out_dir,
            &[],
            0,
            None,
            HWND::default(),
            &ctrl,
            &mut run,
            &mut outcomes,
        );
        assert!(res.is_err(), "corrupted ZIP should fail CRC verification");
        assert_eq!(
            fs::read(&existing).unwrap(),
            b"original-precious-data",
            "original file must be preserved when replacement extraction fails"
        );
        let leftovers: Vec<_> = fs::read_dir(&out_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".lctmp."))
            .collect();
        assert!(leftovers.is_empty(), "staging files must be cleaned up");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn extract_cancellation_after_replace_preserves_existing_file() {
        let root = std::env::temp_dir().join(format!(
            "lc-archive-cancel-replace-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let arch_path = root.join("cancel.zip");
        {
            let f = File::create(&arch_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            zw.start_file("doc.txt", opts).unwrap();
            zw.write_all(&vec![b'X'; 512 * 1024]).unwrap();
            zw.finish().unwrap();
        }

        let out_dir = root.join("out");
        fs::create_dir_all(&out_dir).unwrap();
        let existing = out_dir.join("doc.txt");
        fs::write(&existing, b"keep-original").unwrap();

        let ctrl = TransferControl::new(
            WriteVerb::ExtractArchive,
            arch_path.to_string_lossy().into_owned(),
            out_dir.to_string_lossy().into_owned(),
        );
        ctrl.request_cancel();
        let mut outcomes = Vec::new();
        let mut run = ExtractRun {
            policy: Some(ConflictResolution::Replace),
            ..Default::default()
        };
        let _ = extract_zip_sta(
            &arch_path,
            &out_dir,
            &[],
            0,
            None,
            HWND::default(),
            &ctrl,
            &mut run,
            &mut outcomes,
        );
        assert_eq!(fs::read(&existing).unwrap(), b"keep-original");
        let leftovers: Vec<_> = fs::read_dir(&out_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".lctmp."))
            .collect();
        assert!(leftovers.is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn commit_staged_extract_handles_late_collision_and_identity_mismatch() {
        let root = std::env::temp_dir().join(format!(
            "lc-archive-late-collision-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let ctrl = TransferControl::new(
            WriteVerb::ExtractArchive,
            "src.zip".to_string(),
            root.to_string_lossy().into_owned(),
        );

        // 1. Late collision with KeepBoth preserves colliding file and writes unique sibling.
        let final_pb = root.join("report.txt");
        let (stage_pb, mut stage_f) = create_exclusive_stage_file(&root, "report.txt").unwrap();
        stage_f.write_all(b"extracted-data").unwrap();
        drop(stage_f);
        let mut guard = StageGuard::new(stage_pb);
        // Simulate another process creating report.txt after initial non-existence check.
        fs::write(&final_pb, b"late-arriving-file").unwrap();
        let target = ExtractTarget {
            final_pb: final_pb.clone(),
            replace_identity: None,
            keep_both: false,
        };
        let mut run = ExtractRun {
            policy: Some(ConflictResolution::KeepBoth),
            ..Default::default()
        };
        let mut outcomes = Vec::new();
        let committed = commit_staged_extract(
            &root,
            &mut guard,
            &target,
            14,
            0,
            HWND::default(),
            &ctrl,
            &mut run,
            &mut outcomes,
            "report.txt",
        )
        .unwrap()
        .expect("KeepBoth should commit to unique path");
        assert_ne!(committed, final_pb);
        assert_eq!(fs::read(&final_pb).unwrap(), b"late-arriving-file");
        assert_eq!(fs::read(&committed).unwrap(), b"extracted-data");

        // 2. Identity mismatch on Replace refuses overwrite and cleans up staging file.
        let old_id = capture_file_identity(&WidePath::from_os_str(final_pb.as_os_str())).unwrap();
        // Replace final_pb with a brand-new file (different FileIdentity).
        let other = root.join("other.tmp");
        fs::write(&other, b"newer-replacement-content").unwrap();
        fs::remove_file(&final_pb).unwrap();
        fs::rename(&other, &final_pb).unwrap();

        let (stage_pb2, mut stage_f2) = create_exclusive_stage_file(&root, "report.txt").unwrap();
        stage_f2.write_all(b"stale-extract").unwrap();
        drop(stage_f2);
        let stage_pb2_check = stage_pb2.clone();
        {
            let mut guard2 = StageGuard::new(stage_pb2);
            let target2 = ExtractTarget {
                final_pb: final_pb.clone(),
                replace_identity: Some(old_id),
                keep_both: false,
            };
            let res = commit_staged_extract(
                &root,
                &mut guard2,
                &target2,
                13,
                0,
                HWND::default(),
                &ctrl,
                &mut run,
                &mut outcomes,
                "report.txt",
            );
            assert!(res.is_err(), "stale FileIdentity must block replacement");
        }
        assert!(
            !stage_pb2_check.exists(),
            "StageGuard must delete stage file on error"
        );
        assert_eq!(fs::read(&final_pb).unwrap(), b"newer-replacement-content");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ensure_contained_dir_rejects_junction_traversal() {
        let root = std::env::temp_dir().join(format!(
            "lc-archive-junction-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let _ = fs::remove_dir_all(&root);
        let dest_root = root.join("dest");
        let outside = root.join("outside");
        fs::create_dir_all(&dest_root).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let junction = dest_root.join("escape");
        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction.to_string_lossy(),
                &outside.to_string_lossy(),
            ])
            .status()
            .expect("spawn mklink /J");
        assert!(
            status.success(),
            "mklink /J should succeed without elevation"
        );

        let err = ensure_contained_dir(&dest_root, &junction.join("nested"));
        assert!(err.is_err(), "junction under dest_root must be rejected");
        assert!(
            !outside.join("nested").exists(),
            "must not create directories outside dest_root via junction"
        );

        let _ = fs::remove_dir(&junction);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn clipboard_and_preview_extraction_isolate_same_stem_members_and_windows() {
        let root = std::env::temp_dir().join(format!(
            "lc-archive-clip-iso-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let arch_path = root.join("same_stem.zip");
        {
            let f = File::create(&arch_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("readme.md", opts).unwrap();
            zw.write_all(b"# markdown").unwrap();
            zw.start_file("readme.txt", opts).unwrap();
            zw.write_all(b"plain text").unwrap();
            zw.finish().unwrap();
        }
        let arch_wp = WidePath::from_os_str(arch_path.as_os_str());
        let p_md = read_out(&root, &arch_wp, "readme.md").unwrap();
        let p_txt = read_out(&root, &arch_wp, "readme.txt").unwrap();
        assert_eq!(fs::read(p_md.to_os_string()).unwrap(), b"# markdown");
        assert_eq!(fs::read(p_txt.to_os_string()).unwrap(), b"plain text");

        let batch1 = read_out_to_copy(
            &root,
            &arch_wp,
            &["readme.md".to_string(), "readme.txt".to_string()],
        )
        .unwrap();
        let batch2 = read_out_to_copy(
            &root,
            &arch_wp,
            &["readme.md".to_string(), "readme.txt".to_string()],
        )
        .unwrap();
        assert_eq!(batch1.len(), 2);
        assert_eq!(batch2.len(), 2);
        assert_ne!(
            batch1[0], batch2[0],
            "separate clipboard copies must be isolated in distinct directories"
        );
        assert_eq!(fs::read(batch1[0].to_os_string()).unwrap(), b"# markdown");
        assert_eq!(fs::read(batch2[1].to_os_string()).unwrap(), b"plain text");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wide_archive_listing_caps_intermediate_entries_and_bytes_before_batch_build() {
        let root = std::env::temp_dir().join(format!(
            "lc-archive-wide-cap-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let arch_path = root.join("wide.zip");
        {
            let f = File::create(&arch_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            for i in 0..1_200usize {
                zw.start_file(format!("wide_entry_file_name_{i:05}.txt"), opts)
                    .unwrap();
            }
            zw.finish().unwrap();
        }

        let arch_wp = WidePath::from_os_str(arch_path.as_os_str());
        let cancel = Arc::new(AtomicBool::new(false));

        // 1. Entry count cap stops HashMap growth at max_entries
        let by_count = enumerate_archive_dir_with_limits(
            &arch_wp,
            "",
            None,
            StorageLimits {
                max_entries: 120,
                max_bytes: 96 * 1024 * 1024,
            },
            &cancel,
        )
        .unwrap();
        assert!(by_count.truncated);
        assert_eq!(by_count.batch.entries.len(), 120);

        // 2. Byte budget cap bounds peak intermediate memory strictly within max_bytes
        let byte_cap = 16 * 1024;
        let by_bytes = enumerate_archive_dir_with_limits(
            &arch_wp,
            "",
            None,
            StorageLimits {
                max_entries: 100_000,
                max_bytes: byte_cap,
            },
            &cancel,
        )
        .unwrap();
        assert!(by_bytes.truncated);
        assert!(by_bytes.peak_intermediate_bytes <= byte_cap);
        assert!(by_bytes.batch.entries.len() < 1_200);
        assert!(!by_bytes.batch.entries.is_empty());

        // 3. Default limits return all 1,200 entries untruncated
        let full = enumerate_archive_dir_with_limits(
            &arch_wp,
            "",
            None,
            StorageLimits::default(),
            &cancel,
        )
        .unwrap();
        assert!(!full.truncated);
        assert_eq!(full.batch.entries.len(), 1_200);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pax_parser_handles_malformed_records_and_large_size_and_checked_padding() {
        // Malformed records must never panic
        assert_eq!(parse_pax_headers(b"1 a"), (None, None));
        assert_eq!(parse_pax_headers(b"0 path=a\n"), (None, None));
        assert_eq!(parse_pax_headers("6 path=é\n".as_bytes()), (None, None));

        // Valid PAX path= and >8GiB size=
        let rec1 = "21 path=dir/huge.bin\n";
        let rec2 = "19 size=9000000000\n";
        let combined = format!("{rec1}{rec2}");
        let (p, sz) = parse_pax_headers(combined.as_bytes());
        assert_eq!(p.as_deref(), Some("dir/huge.bin"));
        assert_eq!(sz, Some(9_000_000_000));

        // Checked tar_padded_size rejects overflow
        assert!(tar_padded_size(u64::MAX).is_err());
        assert_eq!(tar_padded_size(513).unwrap(), 1024);
    }

    #[test]
    fn collect_compress_entries_skips_ntfs_junction_directory() {
        let root = std::env::temp_dir().join(format!(
            "lc-compress-junc-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("src");
        let outside = root.join("outside");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(src.join("keep.txt"), b"keep").unwrap();
        fs::write(outside.join("secret.txt"), b"secret").unwrap();

        let junc = src.join("link_out");
        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junc.to_string_lossy(),
                &outside.to_string_lossy(),
            ])
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J failed");

        let ctrl = TransferControl::new(
            crate::shell::ops_sta::WriteVerb::CompressZip,
            String::new(),
            String::new(),
        );
        let mut out = Vec::new();
        let mut total_files = 0u64;
        let mut total_bytes = 0u64;
        let mut outcomes = Vec::new();
        collect_compress_entries(
            &src,
            "src",
            &ctrl,
            &mut out,
            &mut total_files,
            &mut total_bytes,
            &mut OmissionLog::default(),
            &mut outcomes,
        );
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].status, ItemStatus::Skipped);

        assert!(out.iter().any(|e| e.archive_name == "src/keep.txt"));
        assert!(
            !out.iter().any(|e| e.archive_name.contains("secret.txt")),
            "compression must not traverse NTFS junctions"
        );
        assert!(
            !out.iter().any(|e| e.archive_name.contains("link_out")),
            "junction entry itself must be skipped"
        );

        let _ = std::process::Command::new("cmd")
            .args(["/C", "rmdir", &junc.to_string_lossy()])
            .status();
        let _ = fs::remove_dir_all(&root);
    }

    fn wp(p: &Path) -> WidePath {
        WidePath::from_os_str(p.as_os_str())
    }

    static NOT_CANCELLED: AtomicBool = AtomicBool::new(false);

    /// Reads a member as for opening it, below the test folder `root`.
    fn read_out(root: &Path, archive: &WidePath, inner: &str) -> Result<WidePath, ArchiveError> {
        let temp = ArchiveTemp::new(root.join("lc-temp"));
        extract_archive_entry_for_open(&temp, archive, inner, None, &NOT_CANCELLED)
    }

    fn read_out_to_copy(
        root: &Path,
        archive: &WidePath,
        inner: &[String],
    ) -> Result<Vec<WidePath>, ArchiveError> {
        let temp = ArchiveTemp::new(root.join("lc-temp"));
        extract_archive_entries_for_clipboard(&temp, archive, inner, None, &NOT_CANCELLED)
    }

    fn compress_for_test(
        sources: &[WidePath],
        dest: &Path,
        format: ArchiveFormat,
    ) -> (Vec<ItemOutcome>, Option<String>) {
        let ctrl = TransferControl::new(WriteVerb::CompressZip, String::new(), String::new());
        let (outcomes, _, err) = compress_to_archive_sta(sources, &wp(dest), format, &ctrl);
        (outcomes, err)
    }

    fn extract_for_test(
        archive: &Path,
        dest: &Path,
        filter: &[String],
    ) -> (Vec<ItemOutcome>, Option<String>) {
        let ctrl = TransferControl::new(WriteVerb::ExtractArchive, String::new(), String::new());
        let (outcomes, _, err) =
            extract_archive_sta(&wp(archive), &wp(dest), filter, HWND::default(), &ctrl);
        (outcomes, err)
    }

    fn sources_with(outcomes: &[ItemOutcome], want: fn(ItemStatus) -> bool) -> Vec<String> {
        let mut v: Vec<String> = outcomes
            .iter()
            .filter(|o| want(o.status))
            .map(|o| o.source.clone())
            .collect();
        v.sort();
        v
    }

    fn is_skipped(s: ItemStatus) -> bool {
        s == ItemStatus::Skipped
    }

    fn is_failed(s: ItemStatus) -> bool {
        matches!(s, ItemStatus::Failed(_))
    }

    fn make_junction(link: &Path, target: &Path) {
        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &link.to_string_lossy(),
                &target.to_string_lossy(),
            ])
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J failed");
    }

    /// Writes the same members in every readable format and returns the archive paths.
    fn write_all_formats(root: &Path, members: &[(&str, &[u8])]) -> Vec<PathBuf> {
        let zip_path = root.join("m.zip");
        let mut zw = ZipWriter::new(File::create(&zip_path).unwrap());
        for (name, data) in members {
            zw.start_file(*name, SimpleFileOptions::default()).unwrap();
            zw.write_all(data).unwrap();
        }
        zw.finish().unwrap();

        let sz_path = root.join("m.7z");
        let mut sw = ArchiveWriter::create(&sz_path).unwrap();
        for (name, data) in members {
            sw.push_archive_entry(ArchiveEntry::new_file(name), Some(*data))
                .unwrap();
        }
        sw.finish().unwrap();

        let entries: Vec<(&str, bool, &[u8], u64)> =
            members.iter().map(|&(n, d)| (n, false, d, 0)).collect();
        let tar_bytes = build_ustar_bytes(&entries);
        let tar_path = root.join("m.tar");
        fs::write(&tar_path, &tar_bytes).unwrap();
        let tgz_path = root.join("m.tar.gz");
        let mut enc = flate2::write::GzEncoder::new(
            File::create(&tgz_path).unwrap(),
            flate2::Compression::default(),
        );
        enc.write_all(&tar_bytes).unwrap();
        enc.finish().unwrap();
        vec![zip_path, sz_path, tar_path, tgz_path]
    }

    #[test]
    fn only_name_surrogate_tags_are_links() {
        const REPARSE: u32 = FILE_ATTRIBUTE_REPARSE_POINT.0;
        for tag in [
            0xA000_0003, // mount point or junction
            0xA000_000C, // symlink
            0xA000_001D, // WSL symlink
            0xA000_0027, // container link
        ] {
            assert_eq!(classify_reparse(REPARSE, Some(tag)), ReparseKind::Link);
        }
        for tag in [
            0x9000_001A, // OneDrive
            0x9000_701A, // OneDrive, another provider number
            0x8000_0013, // dedup
            0x8000_0017, // WOF
            0x8000_001B, // app execution alias
        ] {
            assert_eq!(classify_reparse(REPARSE, Some(tag)), ReparseKind::Data);
        }
        assert_eq!(classify_reparse(REPARSE, None), ReparseKind::Unknown);
        assert_eq!(classify_reparse(REPARSE, Some(0)), ReparseKind::Unknown);
        assert_eq!(classify_reparse(0x20, None), ReparseKind::Data);
    }

    #[test]
    fn omissions_are_all_counted_but_only_the_first_are_named() {
        let mut log = OmissionLog::default();
        let mut outcomes = Vec::new();
        for i in 0..MAX_NAMED_OMISSIONS + 500 {
            log.push(&mut outcomes, format!("m{i}"), ItemStatus::Skipped);
        }
        assert_eq!(outcomes.len(), MAX_NAMED_OMISSIONS + 500);
        assert_eq!(
            outcomes.iter().filter(|o| !o.source.is_empty()).count(),
            MAX_NAMED_OMISSIONS
        );
        assert_eq!(
            member_label(&"x".repeat(70_000)).len(),
            MAX_MEMBER_LABEL_CHARS
        );
    }

    #[test]
    fn compress_reports_a_junction_as_skipped() {
        let root = make_temp_test_dir("lc_arch_junc_skip");
        let src = root.join("src");
        let outside = root.join("outside");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(src.join("keep.txt"), b"keep").unwrap();
        fs::write(outside.join("secret.txt"), b"secret").unwrap();
        let junc = src.join("link_out");
        make_junction(&junc, &outside);

        for format in [ArchiveFormat::Zip, ArchiveFormat::SevenZ] {
            let dest = root.join(format!("out{}", format.extension()));
            let (outcomes, err) = compress_for_test(&[wp(&src)], &dest, format);
            assert_eq!(err, None);
            assert_eq!(
                sources_with(&outcomes, is_skipped),
                vec![junc.to_string_lossy().into_owned()]
            );
            let out = root.join(format!("x{}", format.extension()));
            let (_, err) = extract_for_test(&dest, &out, &[]);
            assert_eq!(err, None);
            assert_eq!(fs::read(out.join("src/keep.txt")).unwrap(), b"keep");
            assert!(!out.join("src/link_out").exists());

            // Nothing but a link: no empty archive may be left behind as a success.
            let only = root.join(format!("only{}", format.extension()));
            let (outcomes, err) = compress_for_test(&[wp(&junc)], &only, format);
            assert!(err.is_some());
            assert!(!only.exists());
            assert_eq!(sources_with(&outcomes, is_skipped).len(), 1);
            assert!(outcomes.iter().all(|o| o.status != ItemStatus::Completed));
        }

        assert_eq!(
            classify_reparse(FILE_ATTRIBUTE_REPARSE_POINT.0, read_reparse_tag(&junc)),
            ReparseKind::Link
        );
        fs::remove_dir(&junc).unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    /// A cloud file that cannot be downloaded opens normally and then fails while being read.
    /// A byte-range lock past the first chunk gives the same sequence of calls.
    #[test]
    fn compress_reports_a_file_whose_read_fails_and_keeps_the_rest() {
        use windows::Win32::Storage::FileSystem::LockFile;
        let root = make_temp_test_dir("lc_arch_read_fail");
        let src = root.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("a.txt"), b"alpha").unwrap();
        // Incompressible, so the abandoned part is longer than everything written after it.
        let mut x = 1u64;
        let noise: Vec<u8> = (0..1_500_000)
            .map(|_| {
                x = x
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (x >> 33) as u8
            })
            .collect();
        fs::write(src.join("b.bin"), &noise).unwrap();
        fs::write(src.join("c.txt"), b"gamma").unwrap();
        let locker = File::open(src.join("b.bin")).unwrap();
        unsafe { LockFile(HANDLE(locker.as_raw_handle()), 1_200_000, 0, 1000, 0) }.unwrap();

        for format in [ArchiveFormat::Zip, ArchiveFormat::SevenZ] {
            let dest = root.join(format!("out{}", format.extension()));
            let (outcomes, err) = compress_for_test(&[wp(&src)], &dest, format);
            assert_eq!(err, None, "{format:?}");
            assert_eq!(
                sources_with(&outcomes, is_failed),
                vec![src.join("b.bin").to_string_lossy().into_owned()]
            );
            assert_eq!(
                sources_with(&outcomes, |s| s == ItemStatus::Completed).len(),
                2
            );
            assert!(
                fs::metadata(&dest).unwrap().len() < 100_000,
                "{format:?}: the abandoned bytes must not stay in the archive"
            );
            let out = root.join(format!("x{}", format.extension()));
            let (got, err) = extract_for_test(&dest, &out, &[]);
            assert_eq!(err, None, "{format:?}");
            assert_eq!(got.len(), 2);
            assert_eq!(fs::read(out.join("src/a.txt")).unwrap(), b"alpha");
            assert_eq!(fs::read(out.join("src/c.txt")).unwrap(), b"gamma");
        }
        drop(locker);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn extract_renames_unsafe_names_and_reports_what_it_leaves_out() {
        let root = make_temp_test_dir("lc_arch_rename");
        let members: &[(&str, &[u8])] = &[
            ("no_te.txt", b"one"),
            ("no:te.txt", b"two"),
            ("sub/CON.txt", b"three"),
            ("aux/x.txt", b"four"),
            ("doc.txt:stream", b"five"),
            ("../evil.txt", b"bad"),
            ("sub/../../evil.txt", b"bad"),
            ("/abs.txt", b"bad"),
            ("C:/drive.txt", b"bad"),
            ("C:drive.txt", b"bad"),
            ("sub/be\x07ll.txt", b"bad"),
        ];
        for arch in write_all_formats(&root, members) {
            let label = arch.extension().unwrap().to_string_lossy().into_owned();
            let out = root.join(format!("out_{label}"));
            let (outcomes, err) = extract_for_test(&arch, &out, &[]);
            assert_eq!(err, None, "{label}");
            for (name, data) in [
                ("no_te.txt", "one"),
                ("no_te (2).txt", "two"),
                ("sub/_CON.txt", "three"),
                ("_aux/x.txt", "four"),
                ("doc.txt_stream", "five"),
            ] {
                assert_eq!(
                    fs::read(out.join(name)).unwrap_or_default(),
                    data.as_bytes(),
                    "{label}: {name}"
                );
            }
            assert_eq!(
                sources_with(&outcomes, is_skipped),
                vec![
                    "../evil.txt",
                    "/abs.txt",
                    "C:/drive.txt",
                    "C:drive.txt",
                    "sub/../../evil.txt",
                    "sub/be\u{FFFD}ll.txt",
                ],
                "{label}"
            );
            assert_eq!(
                sources_with(&outcomes, |s| s == ItemStatus::Completed).len(),
                5
            );
            assert!(!root.join("evil.txt").exists());

            // A selection reports only what it covers, and never widens to the whole archive.
            let part = root.join(format!("part_{label}"));
            let (outcomes, err) = extract_for_test(&arch, &part, &["sub".to_string()]);
            assert_eq!(err, None);
            assert_eq!(
                sources_with(&outcomes, is_skipped),
                vec!["sub/../../evil.txt", "sub/be\u{FFFD}ll.txt"]
            );
            let none = root.join(format!("none_{label}"));
            let (outcomes, _) = extract_for_test(&arch, &none, &["../evil.txt".to_string()]);
            assert_eq!(sources_with(&outcomes, is_skipped), vec!["../evil.txt"]);
            assert_eq!(outcomes.len(), 1);
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn replace_all_never_replaces_a_member_extracted_in_the_same_run() {
        let root = make_temp_test_dir("lc_arch_same_run");
        let archives = write_all_formats(&root, &[("a_.txt", b"first"), ("a?.txt", b"second")]);
        let out = root.join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("a_.txt"), b"users old file").unwrap();
        let ctrl = TransferControl::new(WriteVerb::ExtractArchive, String::new(), String::new());
        let mut outcomes = Vec::new();
        let mut run = ExtractRun {
            policy: Some(ConflictResolution::Replace),
            ..Default::default()
        };
        extract_zip_sta(
            &archives[0],
            &out,
            &[],
            0,
            None,
            HWND::default(),
            &ctrl,
            &mut run,
            &mut outcomes,
        )
        .unwrap();
        assert_eq!(fs::read(out.join("a_.txt")).unwrap(), b"first");
        assert_eq!(fs::read(out.join("a_ (2).txt")).unwrap(), b"second");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn temp_extraction_keeps_members_with_the_same_disk_name_apart() {
        let root = make_temp_test_dir("lc_arch_temp_same");
        for arch in write_all_formats(&root, &[("q_.txt", b"first"), ("q?.txt", b"second")]) {
            let a = wp(&arch);
            let names = ["q_.txt".to_string(), "q?.txt".to_string()];
            let one = read_out(&root, &a, &names[0]).unwrap();
            let two = read_out(&root, &a, &names[1]).unwrap();
            assert_eq!(fs::read(one.to_os_string()).unwrap(), b"first");
            assert_eq!(fs::read(two.to_os_string()).unwrap(), b"second");

            let clip = read_out_to_copy(&root, &a, &names).unwrap();
            assert_eq!(fs::read(clip[0].to_os_string()).unwrap(), b"first");
            assert_eq!(fs::read(clip[1].to_os_string()).unwrap(), b"second");

            let err = read_out_to_copy(&root, &a, &[names[0].clone(), "gone.txt".to_string()])
                .unwrap_err()
                .to_string();
            assert!(err.contains("gone.txt"), "{err}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tar_links_are_reported_and_the_root_entry_is_not() {
        let root = make_temp_test_dir("lc_arch_tar_link");
        let mut bytes = build_ustar_bytes(&[
            ("link", false, b"", 0),
            ("./", true, b"", 0),
            ("./real.txt", false, b"data", 0),
        ]);
        bytes[156] = b'2';
        let sum: u64 = bytes[..512]
            .iter()
            .enumerate()
            .map(|(i, &b)| u64::from(if (148..156).contains(&i) { b' ' } else { b }))
            .sum();
        bytes[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        let arch = root.join("l.tar");
        fs::write(&arch, &bytes).unwrap();
        let (outcomes, err) = extract_for_test(&arch, &root.join("out"), &[]);
        assert_eq!(err, None);
        assert_eq!(sources_with(&outcomes, is_skipped), vec!["link"]);
        assert_eq!(outcomes.len(), 2);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_later_copy_of_a_tar_member_wins_over_our_own_earlier_one() {
        let root = make_temp_test_dir("lc_arch_tar_twice");
        // "a?.txt" maps to the same disk name but is a different member.
        let tar = root.join("m.tar");
        fs::write(
            &tar,
            build_ustar_bytes(&[
                ("a_.txt", false, b"old", 0),
                ("a?.txt", false, b"other", 0),
                ("a_.txt", false, b"new", 0),
            ]),
        )
        .unwrap();
        // Existing file and choice, then the expected a_.txt, a_ (2).txt and a_ (3).txt.
        type Case = (Option<ConflictResolution>, [Option<&'static str>; 3], usize);
        let cases: [Case; 4] = [
            (None, [Some("new"), Some("other"), None], 2),
            (
                Some(ConflictResolution::Replace),
                [Some("new"), Some("other"), None],
                2,
            ),
            (
                Some(ConflictResolution::KeepBoth),
                [Some("users"), Some("new"), Some("other")],
                2,
            ),
            (
                Some(ConflictResolution::Skip),
                [Some("users"), None, None],
                0,
            ),
        ];
        for (i, (policy, want, completed)) in cases.into_iter().enumerate() {
            let out = root.join(format!("out{i}"));
            fs::create_dir_all(&out).unwrap();
            if policy.is_some() {
                fs::write(out.join("a_.txt"), b"users").unwrap();
            }
            let ctrl =
                TransferControl::new(WriteVerb::ExtractArchive, String::new(), String::new());
            let mut outcomes = Vec::new();
            let mut run = ExtractRun {
                policy,
                ..Default::default()
            };
            extract_tar_sta(
                &tar,
                false,
                &out,
                &[],
                0,
                HWND::default(),
                &ctrl,
                &mut run,
                &mut outcomes,
            )
            .unwrap();
            let got = ["a_.txt", "a_ (2).txt", "a_ (3).txt"]
                .map(|n| fs::read_to_string(out.join(n)).ok());
            assert_eq!(got, want.map(|w| w.map(str::to_string)), "{policy:?}");
            // One outcome per member path, and each completed one names a different file.
            assert_eq!(outcomes.len(), 2, "{policy:?}: {outcomes:?}");
            let files: HashSet<_> = outcomes
                .iter()
                .filter(|o| o.status == ItemStatus::Completed)
                .map(|o| o.destination.clone())
                .collect();
            assert_eq!(files.len(), completed, "{policy:?}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    /// Unlike TAR, 7z has no "later copy wins" rule: these are separate files, for example
    /// two files of the same name that were compressed from different folders.
    #[test]
    fn sevenz_members_with_the_same_path_are_both_kept() {
        let root = make_temp_test_dir("lc_arch_7z_twice");
        fs::create_dir_all(root.join("one")).unwrap();
        fs::create_dir_all(root.join("two")).unwrap();
        fs::write(root.join("one/x.txt"), b"from one").unwrap();
        fs::write(root.join("two/x.txt"), b"from two").unwrap();
        let arch = root.join("m.7z");
        let (_, err) = compress_for_test(
            &[wp(&root.join("one/x.txt")), wp(&root.join("two/x.txt"))],
            &arch,
            ArchiveFormat::SevenZ,
        );
        assert_eq!(err, None);
        let out = root.join("out");
        let (outcomes, err) = extract_for_test(&arch, &out, &[]);
        assert_eq!(err, None);
        assert_eq!(outcomes.len(), 2);
        assert_eq!(fs::read(out.join("x.txt")).unwrap(), b"from one");
        assert_eq!(fs::read(out.join("x (2).txt")).unwrap(), b"from two");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_member_blocked_by_another_fails_alone() {
        let root = make_temp_test_dir("lc_arch_blocked");
        let members: &[(&str, &[u8])] = &[
            ("aux", b"file"),
            ("_aux/in.txt", b"blocked by the file"),
            ("_con/in.txt", b"in folder"),
            ("con", b"blocked by the folder"),
            ("later.txt", b"later"),
        ];
        for arch in write_all_formats(&root, members) {
            let label = arch.extension().unwrap().to_string_lossy().into_owned();
            let out = root.join(format!("out_{label}"));
            let (outcomes, err) = extract_for_test(&arch, &out, &[]);
            assert_eq!(err, None, "{label}");
            assert_eq!(
                sources_with(&outcomes, is_failed),
                vec!["_aux/in.txt", "con"],
                "{label}"
            );
            assert_eq!(outcomes.len(), 5);
            assert_eq!(fs::read(out.join("_aux")).unwrap(), b"file");
            assert_eq!(fs::read(out.join("_con/in.txt")).unwrap(), b"in folder");
            assert_eq!(fs::read(out.join("later.txt")).unwrap(), b"later");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn compress_makes_no_archive_when_every_file_fails() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = make_temp_test_dir("lc_arch_all_fail");
        let src = root.join("src");
        let empty = root.join("empty");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&empty).unwrap();
        fs::write(src.join("a.txt"), b"alpha").unwrap();
        let locker = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(src.join("a.txt"))
            .unwrap();
        for format in [ArchiveFormat::Zip, ArchiveFormat::SevenZ] {
            let dest = root.join(format!("out{}", format.extension()));
            let (outcomes, err) = compress_for_test(&[wp(&src)], &dest, format);
            assert!(err.is_some(), "{format:?}");
            assert!(!dest.exists());
            assert!(outcomes.iter().all(|o| is_failed(o.status)));

            let dest = root.join(format!("empty{}", format.extension()));
            let (_, err) = compress_for_test(&[wp(&empty)], &dest, format);
            assert_eq!(err, None);
            assert!(dest.exists());
        }
        drop(locker);
        let _ = fs::remove_dir_all(&root);
    }

    /// Rows as `(name, attributes, size, time)`, sorted because a listing has no fixed order.
    fn listing_rows(listing: &ArchiveListing) -> Vec<(String, u32, u64, u64)> {
        let batch = &listing.batch;
        let mut rows: Vec<_> = batch
            .entries
            .iter()
            .map(|r| {
                let start = r.name_offset as usize;
                let name = &batch.name_arena[start..start + r.name_len as usize];
                let name = String::from_utf16_lossy(name);
                (name, r.attrs, r.size, r.modified_ft)
            })
            .collect();
        rows.sort();
        rows
    }

    fn list_with(
        cache: &ArchiveIndexCache,
        archive: &Path,
        inner: &str,
    ) -> Result<ArchiveListing, ArchiveError> {
        enumerate_archive_dir_with_cache(
            &wp(archive),
            inner,
            None,
            StorageLimits::default(),
            cache,
            &Arc::new(AtomicBool::new(false)),
        )
    }

    fn any_age_cache() -> ArchiveIndexCache {
        ArchiveIndexCache::new(Duration::ZERO)
    }

    fn is_empty(cache: &ArchiveIndexCache) -> bool {
        cache.last.lock().unwrap().is_none()
    }

    #[test]
    fn a_second_folder_is_listed_from_the_index_with_the_same_rows() {
        let root = make_temp_test_dir("lc_index_same");
        let archives = write_all_formats(
            &root,
            &[
                ("top.txt", b"1"),
                ("Docs/a.txt", b"22"),
                ("docs/B.txt", b"333"),
                ("docs/deep/er/c.txt", b"4444"),
                ("back\\slash\\d.txt", b"55555"),
                ("./dot//e.txt", b"666666"),
                ("../unsafe.txt", b"7"),
                ("docs", b"file and folder"),
                ("dir only/", b""),
            ],
        );
        for archive in &archives {
            let cache = any_age_cache();
            assert!(!list_with(&cache, archive, "").unwrap().from_index);
            let indexed = is_archive_path(&wp(archive)) != Some(ArchiveFormat::SevenZ);
            for inner in [
                "",
                "docs",
                "DOCS/deep",
                "back/slash",
                "dot",
                "dir only",
                "no",
            ] {
                let again = list_with(&cache, archive, inner).unwrap();
                let fresh = list_with(&any_age_cache(), archive, inner).unwrap();
                assert_eq!(again.from_index, indexed, "{archive:?} {inner}");
                assert!(!fresh.from_index);
                assert_eq!(
                    listing_rows(&again),
                    listing_rows(&fresh),
                    "{archive:?} {inner}"
                );
                assert_eq!(again.peak_intermediate_bytes, fresh.peak_intermediate_bytes);
            }
        }
        // Only the archive read last is kept.
        let cache = any_age_cache();
        list_with(&cache, &archives[0], "").unwrap();
        list_with(&cache, &archives[2], "").unwrap();
        assert!(!list_with(&cache, &archives[0], "").unwrap().from_index);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_changed_archive_is_never_listed_from_the_old_index() {
        let root = make_temp_test_dir("lc_index_stale");
        let archive = root.join("a.tar");
        let tar = |name: &str| build_ustar_bytes(&[(name, false, b"data", 5)]);
        let names = |listing: ArchiveListing| -> Vec<String> {
            assert!(!listing.from_index);
            listing_rows(&listing).into_iter().map(|r| r.0).collect()
        };
        let set_mtime = |at: SystemTime| {
            let file = OpenOptions::new().write(true).open(&archive).unwrap();
            file.set_modified(at).unwrap();
        };
        let old = SystemTime::now() - Duration::from_secs(3600);
        let cache = any_age_cache();
        fs::write(&archive, tar("one")).unwrap();
        set_mtime(old);
        assert_eq!(names(list_with(&cache, &archive, "").unwrap()), ["one"]);
        assert!(list_with(&cache, &archive, "").unwrap().from_index);

        // Same size and same last-write time.
        std::thread::sleep(Duration::from_millis(50));
        fs::write(&archive, tar("two")).unwrap();
        set_mtime(old);
        assert_eq!(names(list_with(&cache, &archive, "").unwrap()), ["two"]);

        // Replaced by another file while browsing.
        std::thread::sleep(Duration::from_millis(50));
        let other = root.join("other");
        fs::write(&other, tar("six")).unwrap();
        fs::rename(&other, &archive).unwrap();
        set_mtime(old);
        assert_eq!(names(list_with(&cache, &archive, "").unwrap()), ["six"]);

        // Overwritten by a program that still has it open.
        std::thread::sleep(Duration::from_millis(50));
        let mut writer = OpenOptions::new().write(true).open(&archive).unwrap();
        writer.write_all(&tar("ten")).unwrap();
        assert_eq!(names(list_with(&cache, &archive, "").unwrap()), ["ten"]);
        std::thread::sleep(Duration::from_millis(50));
        writer.rewind().unwrap();
        writer.write_all(&tar("red")).unwrap();
        assert_eq!(names(list_with(&cache, &archive, "").unwrap()), ["red"]);
        drop(writer);

        // Deleted: the index must not hide that, and must not keep the file in use.
        fs::remove_file(&archive).unwrap();
        assert!(list_with(&cache, &archive, "").is_err());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_partial_or_uncertain_index_is_not_kept() {
        let root = make_temp_test_dir("lc_index_partial");
        let archives = write_all_formats(&root, &[("a.txt", b"aaaa"), ("d/b.txt", b"bbbb")]);

        for archive in &archives {
            let cache = any_age_cache();
            let cancelled = enumerate_archive_dir_with_cache(
                &wp(archive),
                "",
                None,
                StorageLimits::default(),
                &cache,
                &Arc::new(AtomicBool::new(true)),
            );
            assert_eq!(cancelled.unwrap_err(), ArchiveError::Cancelled);
            assert!(is_empty(&cache));

            // Just written, so it may change again within the same time step.
            let cache = ArchiveIndexCache::new(MIN_INDEXED_FILE_AGE);
            list_with(&cache, archive, "").unwrap();
            assert!(is_empty(&cache));
        }

        let tar = build_ustar_bytes(&[
            ("a.txt", false, b"aaaa", 0),
            ("big.bin", false, &[7u8; 400_000], 0),
        ]);
        let cut = root.join("cut.tar");
        fs::write(&cut, &tar[..60_000]).unwrap();
        let cache = any_age_cache();
        assert_eq!(
            list_with(&cache, &cut, "").unwrap_err().to_string(),
            "Failed reading TAR archive: Truncated TAR payload"
        );
        assert!(is_empty(&cache));

        let mut bytes = fs::read(&archives[0]).unwrap();
        let second = bytes[4..]
            .windows(4)
            .position(|w| w == b"PK\x03\x04")
            .unwrap()
            + 4;
        bytes[second] = b'X';
        let bad = root.join("bad-header.zip");
        fs::write(&bad, &bytes).unwrap();
        let err = list_with(&cache, &bad, "").unwrap_err().to_string();
        assert!(err.starts_with("Failed to read ZIP entry: "), "{err}");
        assert!(is_empty(&cache));

        let mut index = ArchiveIndex::new(ArchiveStamp {
            path: wp(&cut),
            identity: capture_file_identity(&wp(&cut)).unwrap(),
            size: 0,
            last_write_ft: 0,
            change_ft: 0,
        });
        let long = ["x".repeat(1 << 20)];
        let kept = (0..100).take_while(|_| index.push(&long, false, 0, 0));
        assert_eq!(kept.count(), 15);
        fs::remove_dir_all(&root).unwrap();
    }

    struct CountingReader<R> {
        inner: R,
        read: Arc<AtomicU64>,
    }

    impl<R: Read> Read for CountingReader<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.read.fetch_add(n as u64, Ordering::Relaxed);
            Ok(n)
        }
    }

    impl<R: Seek> Seek for CountingReader<R> {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            self.inner.seek(to)
        }
    }

    #[test]
    fn listing_seeks_past_tar_data_and_reads_near_zip_headers_once() {
        let data = vec![1u8; 3_000_000];
        let tar = build_ustar_bytes(&[("a", false, &data, 0), ("b", false, &data, 0)]);
        let read = Arc::new(AtomicU64::new(0));
        let counting = |bytes: Vec<u8>| CountingReader {
            inner: io::Cursor::new(bytes),
            read: read.clone(),
        };
        let mut reader = BufReader::new(counting(tar.clone()));
        let mut names = Vec::new();
        while let Some(hdr) = next_tar_entry(&mut reader).unwrap() {
            names.push(hdr.name);
            let skip = tar_padded_size(hdr.size).unwrap();
            seek_past_bytes(&mut reader, tar.len() as u64, skip).unwrap();
        }
        assert_eq!(names, ["a", "b"]);
        assert!(read.load(Ordering::Relaxed) < 64 * 1024);

        let mut zw = ZipWriter::new(io::Cursor::new(Vec::new()));
        for i in 0..500 {
            zw.start_file(format!("f{i}"), SimpleFileOptions::default())
                .unwrap();
        }
        let bytes = zw.finish().unwrap().into_inner();
        let size = bytes.len() as u64;
        read.store(0, Ordering::Relaxed);
        let mut zip = ZipArchive::new(NearSeekReader::new(counting(bytes))).unwrap();
        for i in 0..500 {
            assert_eq!(
                zip.by_index_raw(i).unwrap().name().unwrap(),
                format!("f{i}")
            );
        }
        assert!(read.load(Ordering::Relaxed) < size * 3);
    }

    #[test]
    fn near_seek_reader_reads_the_same_bytes_as_a_plain_seek() {
        let bytes: Vec<u8> = (0..60_000u32).map(|i| (i * 31 % 251) as u8).collect();
        let mut plain = io::Cursor::new(bytes.clone());
        let mut near = NearSeekReader::new(io::Cursor::new(bytes));
        let mut seed = 1u64;
        let mut next = |below: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) % below
        };
        for _ in 0..5_000 {
            let to = match next(6) {
                0 => SeekFrom::End(-(next(60_000) as i64)),
                1 => SeekFrom::Current(next(300) as i64),
                2 => SeekFrom::Start(next(70_000)),
                _ => SeekFrom::Start(plain.position().saturating_sub(100) + next(400)),
            };
            assert_eq!(near.seek(to).unwrap(), plain.seek(to).unwrap());
            let mut want = vec![0u8; next(200) as usize];
            let mut got = want.clone();
            let n = plain.read(&mut want).unwrap();
            let mut filled = 0;
            while filled < n {
                let more = near.read(&mut got[filled..n]).unwrap();
                assert!(more > 0);
                filled += more;
            }
            assert_eq!(got, want);
            assert_eq!(near.stream_position().unwrap(), plain.position());
        }
    }

    fn files_below(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(files_below(&path));
            } else {
                out.push(path);
            }
        }
        out
    }

    fn preview(
        temp: &ArchiveTemp,
        archive: &Path,
        inner: &str,
        max_bytes: u64,
        cancel: &AtomicBool,
    ) -> Result<WidePath, ArchiveError> {
        let item = TempItem::new(&wp(archive), inner)?;
        let dir = item.dir(temp, true)?;
        let result = item.extract_into(temp, &dir, None, max_bytes, cancel, &mut None);
        or_cancelled(result, cancel)
    }

    #[test]
    fn a_preview_stops_at_the_limit_even_if_the_archive_lies_about_the_size() {
        let root = make_temp_test_dir("lc_preview_limit");
        let big = vec![0u8; 3 * 1024 * 1024];
        let mut archives = write_all_formats(&root, &[("big.bin", &big), ("small.txt", b"s")]);

        let lying = root.join("lying.zip");
        let mut bytes = fs::read(&archives[0]).unwrap();
        let size = (big.len() as u32).to_le_bytes();
        let mut patched = 0;
        for i in 0..bytes.len() - 4 {
            if bytes[i..i + 4] == size {
                bytes[i..i + 4].copy_from_slice(&10u32.to_le_bytes());
                patched += 1;
            }
        }
        assert!(patched >= 2, "the local and the central header");
        fs::write(&lying, bytes).unwrap();
        archives.push(lying.clone());

        // Whatever the archive says, what counts is what comes out.
        let mut out = File::create(root.join("out")).unwrap();
        let mut data = io::repeat(0).take(8 * 1024 * 1024);
        let err = copy_member(&mut data, &mut out, 1024 * 1024, &NOT_CANCELLED).unwrap_err();
        assert!(err.to_string().contains("larger than 1 MB"), "{err}");
        assert!(out.metadata().unwrap().len() <= 1024 * 1024);

        let base = root.join("lc-temp");
        let temp = ArchiveTemp::new(base.clone());
        for archive in &archives {
            let err = preview(&temp, archive, "big.bin", 1024 * 1024, &NOT_CANCELLED)
                .unwrap_err()
                .to_string();
            // The ZIP library itself stops where the size in the header is exceeded.
            let expected = if *archive == lying {
                "larger than its declared"
            } else {
                "larger than 1 MB"
            };
            assert!(err.contains(expected), "{archive:?}: {err}");
            let left: Vec<_> = files_below(&base)
                .into_iter()
                .filter(|p| p.extension().is_none_or(|e| e != "lock"))
                .collect();
            assert!(left.is_empty(), "{archive:?}: {left:?}");
        }
        for archive in &archives[..4] {
            let small = preview(&temp, archive, "small.txt", 1, &NOT_CANCELLED).unwrap();
            assert_eq!(fs::read(small.to_os_string()).unwrap(), b"s");
            fs::remove_file(small.to_os_string()).unwrap();
        }
        drop(temp);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_cancelled_preview_stops_inside_a_member_and_while_skipping_one() {
        let root = make_temp_test_dir("lc_preview_cancel");
        let big = vec![0u8; 8 * 1024 * 1024];
        let mut archives = write_all_formats(&root, &[("big.bin", &big), ("last.txt", b"s")]);
        let solid = root.join("solid.7z");
        let mut sw = ArchiveWriter::create(&solid).unwrap();
        sw.push_archive_entries(
            vec![
                ArchiveEntry::new_file("big.bin"),
                ArchiveEntry::new_file("last.txt"),
            ],
            vec![
                sevenz_rust2::SourceReader::new(&big[..]),
                sevenz_rust2::SourceReader::new(&b"s"[..]),
            ],
        )
        .unwrap();
        sw.finish().unwrap();
        archives.push(solid);

        // Cancelled at the first data of the member that is wanted.
        for archive in &archives {
            let format = is_archive_path(&wp(archive)).unwrap();
            let segs = ["big.bin".to_string()];
            let cancel = AtomicBool::new(false);
            let mut out = File::create(root.join("out")).unwrap();
            let err = extract_single_entry(format, archive, &segs, None, &cancel, &mut |_, r| {
                r.read_exact(&mut [0u8; 1])?;
                cancel.store(true, Ordering::Release);
                copy_member(r, &mut out, u64::MAX, &cancel).map(|_| ())
            })
            .unwrap_err();
            assert_eq!(err, ArchiveError::Cancelled, "{archive:?}");
            assert_eq!(out.metadata().unwrap().len(), 0, "{archive:?}");
        }

        // Cancelled while the data before the wanted member is decompressed.
        for archive in [&archives[3], &archives[4]] {
            let base = root.join("lc-temp");
            let temp = ArchiveTemp::new(base.clone());
            let cancel = AtomicBool::new(false);
            let result = std::thread::scope(|scope| {
                scope.spawn(|| {
                    let deadline = Instant::now() + Duration::from_secs(20);
                    while files_below(&base).len() < 2 && Instant::now() < deadline {
                        std::thread::yield_now();
                    }
                    cancel.store(true, Ordering::Release);
                });
                preview(&temp, archive, "last.txt", u64::MAX, &cancel)
            });
            assert_eq!(result, Err(ArchiveError::Cancelled), "{archive:?}");
            drop(temp);
            fs::remove_dir_all(&base).unwrap();
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_tar_item_that_is_cut_short_is_reported_and_not_handed_out() {
        let root = make_temp_test_dir("lc_tar_cut");
        // With and without padding after the data.
        for size in [4096usize, 5000] {
            let data = vec![b'x'; size];
            let whole =
                build_ustar_bytes(&[("whole.txt", false, b"w", 0), ("cut.bin", false, &data, 0)]);
            // Header and data of the first item, header of the second, then 1000 bytes.
            let cut = &whole[..3 * 512 + 1000];
            let tar = root.join("cut.tar");
            fs::write(&tar, cut).unwrap();
            let tgz = root.join("cut.tar.gz");
            let mut enc = flate2::write::GzEncoder::new(
                File::create(&tgz).unwrap(),
                flate2::Compression::default(),
            );
            enc.write_all(cut).unwrap();
            enc.finish().unwrap();

            for archive in [&tar, &tgz] {
                let base = root.join("lc-temp");
                let temp = ArchiveTemp::new(base.clone());
                let a = wp(archive);
                let copy = |names: &[&str]| {
                    let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
                    extract_archive_entries_for_clipboard(&temp, &a, &names, None, &NOT_CANCELLED)
                };
                let results = [
                    preview(&temp, archive, "cut.bin", u64::MAX, &NOT_CANCELLED).map(|p| vec![p]),
                    extract_archive_entry_for_open(&temp, &a, "cut.bin", None, &NOT_CANCELLED)
                        .map(|p| vec![p]),
                    copy(&["cut.bin"]),
                    copy(&["whole.txt", "cut.bin"]),
                ];
                for (i, result) in results.into_iter().enumerate() {
                    let err = result.unwrap_err().to_string();
                    assert!(err.contains("damaged"), "{archive:?}, {size}, {i}: {err}");
                }
                let left: Vec<_> = files_below(&base)
                    .into_iter()
                    .filter(|p| p.extension().is_none_or(|e| e != "lock"))
                    .collect();
                assert!(left.is_empty(), "{archive:?}, {size}: {left:?}");
                let read = copy(&["whole.txt"]).unwrap();
                assert_eq!(fs::read(read[0].to_os_string()).unwrap(), b"w");
                drop(temp);
                fs::remove_dir_all(&base).unwrap();
            }
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_password_is_asked_for_again_and_is_written_nowhere() {
        let root = make_temp_test_dir("lc_preview_password");
        let zip_path = root.join("secret.zip");
        let mut zw = ZipWriter::new(File::create(&zip_path).unwrap());
        let opts =
            SimpleFileOptions::default().with_aes_encryption(zip::AesMode::Aes256, "hunter2");
        for name in ["a/key.txt", "b/key.txt"] {
            zw.start_file(name, opts).unwrap();
            zw.write_all(b"the contents of the key").unwrap();
        }
        zw.finish().unwrap();
        let sz_path = root.join("secret.7z");
        let mut sw = ArchiveWriter::create(&sz_path).unwrap();
        sw.set_content_methods(vec![
            sevenz_rust2::encoder_options::AesEncoderOptions::new("hunter2".into()).into(),
            sevenz_rust2::EncoderMethod::LZMA2.into(),
        ]);
        sw.set_encrypt_header(false);
        for name in ["a/key.txt", "b/key.txt"] {
            sw.push_archive_entry(
                ArchiveEntry::new_file(name),
                Some(&b"the contents of the key"[..]),
            )
            .unwrap();
        }
        sw.finish().unwrap();

        let base = root.join("lc-temp");
        for archive in [zip_path, sz_path] {
            let temp = ArchiveTemp::new(base.clone());
            let a = wp(&archive);
            let names = ["a/key.txt".to_string(), "b/key.txt".to_string()];
            let view = |pw| {
                extract_archive_entry_for_preview(
                    &temp,
                    &a,
                    &names[0],
                    pw,
                    &NOT_CANCELLED,
                    &mut None,
                )
            };
            let copy =
                |pw| extract_archive_entries_for_clipboard(&temp, &a, &names, pw, &NOT_CANCELLED);
            assert_eq!(view(None), Err(ArchiveError::PasswordRequired));
            assert_eq!(view(Some("wrong")), Err(ArchiveError::WrongPassword));
            assert_eq!(copy(None), Err(ArchiveError::PasswordRequired));
            assert_eq!(copy(Some("wrong")), Err(ArchiveError::WrongPassword));
            assert!(
                files_below(&base)
                    .iter()
                    .all(|p| p.extension().is_some_and(|e| e == "lock"))
            );
            let mut read = copy(Some("hunter2")).unwrap();
            read.push(view(Some("hunter2")).unwrap());
            for path in read {
                assert_eq!(
                    fs::read(path.to_os_string()).unwrap(),
                    b"the contents of the key"
                );
            }
            drop(temp);
            for path in files_below(&base) {
                assert!(!path.to_string_lossy().contains("hunter2"));
                assert!(!String::from_utf8_lossy(&fs::read(&path).unwrap()).contains("hunter2"));
            }
            fs::remove_dir_all(&base).unwrap();
        }
        let _ = fs::remove_dir_all(&root);
    }
}
