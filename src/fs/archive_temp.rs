//! Temp files for items read out of archives.
//!
//! Every running LightCommander has a folder of its own in `LightCommander-ArchiveItems`, next to
//! a `.lock` file with the same name that it keeps open without sharing. So another process can
//! open that file only when the owner is gone, and only then may it clean up that folder.
//!
//! A folder holds:
//! - `stage`: files that are still being written.
//! - `view`: files for Quick Look, which nobody else is given. They go when the owner exits.
//! - `open` and `clip`: files given to another program or to the clipboard, which can still need
//!   them after the owner has exited. The lock file lists what was put there. Only a file that is
//!   still exactly as listed is ever deleted, so work that a program saved there stays. The change
//!   time is compared too: Windows sets it on every write, even if the write time is set back.

use super::archive::move_stage_without_overwrite;
use crate::model::location::WidePath;
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO,
    FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FileBasicInfo, FileDispositionInfo, GetFileInformationByHandleEx,
    SetFileInformationByHandle,
};
use windows::Win32::System::SystemInformation::GetTickCount64;

const BASE_DIR: &str = "LightCommander-ArchiveItems";
const STAGE: &str = "stage";
const VIEW: &str = "view";
const OPEN: &str = "open";
const CLIP: &str = "clip";
/// Quick Look files are kept for stepping back until they take more than this.
const MAX_VIEW_BYTES: u64 = 1024 * 1024 * 1024;
/// A paste that is still running, or a program that was only given a path, may need a file for
/// a while after it left the clipboard.
const KEEP_GIVEN_FILES: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_LIST_BYTES: u64 = 64 * 1024 * 1024;

/// The size, last write time and change time of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct FileState {
    size: u64,
    written: i64,
    changed: i64,
}

/// Path below the folder of the owner in lower case, and what the file was like there.
type GivenFiles = HashSet<(String, FileState)>;

pub struct ArchiveTemp {
    base: PathBuf,
    state: Mutex<State>,
}

enum State {
    Unused,
    Ready(OwnFolder),
    /// The lock file stays open if something is left, until the process ends.
    Closed {
        _lock: Option<File>,
    },
}

struct OwnFolder {
    dir: PathBuf,
    lock: File,
    next: u64,
    /// Folders in `view` with the size of their file, least recently used first.
    views: Vec<(PathBuf, u64)>,
}

/// A file that is being written. It is deleted on drop unless it was published.
pub struct Stage {
    path: PathBuf,
    file: Option<File>,
    published: bool,
}

impl Stage {
    pub fn file(&mut self) -> io::Result<&mut File> {
        self.file
            .as_mut()
            .ok_or_else(|| io::Error::other("The temp file is already closed."))
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        drop(self.file.take());
        if !self.published {
            let _ = fs::remove_file(&self.path);
        }
    }
}

impl ArchiveTemp {
    pub fn new(base: PathBuf) -> Self {
        Self {
            base,
            state: Mutex::new(State::Unused),
        }
    }

    pub fn default_base() -> PathBuf {
        let temp = std::env::temp_dir();
        if cfg!(test) {
            temp.join(format!("lc-test-archive-items-{}", std::process::id()))
        } else {
            temp.join(BASE_DIR)
        }
    }

    fn with_folder<T>(&self, f: impl FnOnce(&mut OwnFolder) -> io::Result<T>) -> io::Result<T> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let State::Unused = *state {
            *state = State::Ready(OwnFolder::create(&self.base)?);
        }
        match &mut *state {
            State::Ready(folder) => f(folder),
            _ => Err(io::Error::other("LightCommander is closing.")),
        }
    }

    pub fn stage(&self) -> io::Result<Stage> {
        self.with_folder(|own| {
            let path = extended(&own.numbered(STAGE));
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)?;
            Ok(Stage {
                path,
                file: Some(file),
                published: false,
            })
        })
    }

    /// The folder for the Quick Look file that belongs to `key`.
    pub fn view_dir(&self, key: u64) -> io::Result<PathBuf> {
        self.keyed_dir(VIEW, key)
    }

    /// The folder for the file that belongs to `key` and is opened in another program.
    pub fn open_dir(&self, key: u64) -> io::Result<PathBuf> {
        self.keyed_dir(OPEN, key)
    }

    fn keyed_dir(&self, kind: &str, key: u64) -> io::Result<PathBuf> {
        self.with_folder(|own| {
            let dir = own.dir.join(kind).join(format!("{key:016x}"));
            match fs::create_dir(extended(&dir)) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e),
                _ => Ok(dir),
            }
        })
    }

    /// A new folder for the files of one copy to the clipboard.
    pub fn new_clip_dir(&self) -> io::Result<PathBuf> {
        self.with_folder(|own| {
            let dir = own.numbered(CLIP);
            fs::create_dir(extended(&dir))?;
            Ok(dir)
        })
    }

    /// Moves a finished file to `target`, below one of the folders above. A file that is already
    /// there stays: it is the same item, read at the same time by another thread.
    pub fn publish(&self, mut stage: Stage, target: &Path) -> io::Result<()> {
        drop(stage.file.take());
        // Nobody can write to the file until it is listed.
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
            .open(&stage.path)?;
        self.with_folder(|own| {
            let rel = target
                .strip_prefix(&own.dir)
                .map_err(|_| io::Error::other("Not a folder for archive items."))?;
            match move_stage_without_overwrite(&stage.path, target) {
                Ok(()) => stage.published = true,
                Err(_) if extended(target).is_file() => return Ok(()),
                Err(e) => return Err(io::Error::other(e.message())),
            }
            // Listed last, since moving a file sets its change time. A file that did not get
            // listed can be used all the same. It is only never deleted.
            if !rel.starts_with(VIEW)
                && let Ok(state) = file_state(&file)
            {
                let line = format!(
                    "{}\t{}\t{}\t{}\n",
                    rel.to_string_lossy(),
                    state.size,
                    state.written,
                    state.changed
                );
                let _ = own.lock.write_all(line.as_bytes());
            }
            Ok(())
        })
    }

    /// Notes that the Quick Look file in `dir` was asked for now, and deletes the ones not used
    /// for longest while all of them take too much space. The last two always stay, since one can
    /// still be on screen while the other is about to replace it.
    pub fn used_view(&self, dir: &Path, size: u64) {
        self.trim_views(dir, size, MAX_VIEW_BYTES);
    }

    fn trim_views(&self, dir: &Path, size: u64, max: u64) {
        let _ = self.with_folder(|own| {
            own.views.retain(|(d, _)| d != dir);
            own.views.push((dir.to_path_buf(), size));
            let mut total: u64 = own.views.iter().map(|(_, size)| size).sum();
            let mut i = 0;
            while total > max && i + 2 < own.views.len() {
                if remove_tree(&own.views[i].0, None, &|| false) {
                    total -= own.views.remove(i).1;
                } else {
                    // Still open somewhere. It is tried again next time.
                    i += 1;
                }
            }
            Ok(())
        });
    }

    /// Deletes a folder from `new_clip_dir` whose files were not given to anyone.
    pub fn discard(&self, dir: &Path) {
        remove_tree(dir, None, &|| false);
    }

    /// Deletes what only this process used. Nothing can be added afterwards.
    pub fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let old = std::mem::replace(&mut *state, State::Closed { _lock: None });
        if let State::Ready(own) = old {
            remove_tree(&own.dir.join(VIEW), None, &|| false);
            for kind in [STAGE, OPEN, CLIP] {
                // Fails if files were given away, or if one is still being written.
                let _ = fs::remove_dir(extended(&own.dir.join(kind)));
            }
            if fs::remove_dir(extended(&own.dir)).is_ok() {
                let _ = delete_by_handle(&own.lock);
            } else {
                *state = State::Closed {
                    _lock: Some(own.lock),
                };
            }
        }
        if cfg!(test) {
            let _ = fs::remove_dir(&self.base);
        }
    }

    /// Deletes what processes that have ended left behind, unless something can still use it.
    /// `clipboard` returns the files on the clipboard, or `None` if they cannot be read.
    /// Returns false if it ended early because of `stop`.
    pub fn sweep(
        &self,
        clipboard: &dyn Fn() -> Option<Vec<WidePath>>,
        stop: &dyn Fn() -> bool,
    ) -> bool {
        let now = SystemTime::now();
        let up = Duration::from_millis(unsafe { GetTickCount64() });
        let started = now.checked_sub(up).unwrap_or(UNIX_EPOCH);
        sweep_base(&self.base, now, started, clipboard, stop)
    }
}

impl OwnFolder {
    fn create(base: &Path) -> io::Result<Self> {
        fs::create_dir_all(extended(base))?;
        if !is_real_dir(base) {
            return Err(io::Error::other(format!(
                "'{}' is a link, not a folder.",
                base.display()
            )));
        }
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        for n in 0..64 {
            let name = format!("{}-{nanos:x}-{n}", std::process::id());
            // The lock comes first, so that nobody sees the folder without it.
            let lock = OpenOptions::new()
                .write(true)
                .create_new(true)
                .access_mode(GENERIC_READ.0 | GENERIC_WRITE.0 | DELETE.0)
                .share_mode(0)
                .open(extended(&base.join(format!("{name}.lock"))));
            let lock = match lock {
                Ok(lock) => lock,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            };
            let dir = base.join(name);
            fs::create_dir(extended(&dir))?;
            for kind in [STAGE, VIEW, OPEN, CLIP] {
                fs::create_dir(extended(&dir.join(kind)))?;
            }
            return Ok(Self {
                dir,
                lock,
                next: 0,
                views: Vec::new(),
            });
        }
        Err(io::Error::other(
            "Could not create a folder for temp files.",
        ))
    }

    fn numbered(&mut self, kind: &str) -> PathBuf {
        self.next += 1;
        self.dir.join(kind).join(self.next.to_string())
    }
}

fn sweep_base(
    base: &Path,
    now: SystemTime,
    windows_started: SystemTime,
    clipboard: &dyn Fn() -> Option<Vec<WidePath>>,
    stop: &dyn Fn() -> bool,
) -> bool {
    if !is_real_dir(base) {
        return true;
    }
    let Ok(entries) = fs::read_dir(extended(base)) else {
        return true;
    };
    for entry in entries.flatten() {
        if stop() {
            return false;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(owner) = name.strip_suffix(".lock")
            && is_owner_name(owner)
        {
            sweep_owner(base, owner, now, windows_started, clipboard, stop);
        }
    }
    !stop()
}

fn is_owner_name(name: &str) -> bool {
    let parts: Vec<&str> = name.split('-').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn sweep_owner(
    base: &Path,
    owner: &str,
    now: SystemTime,
    windows_started: SystemTime,
    clipboard: &dyn Fn() -> Option<Vec<WidePath>>,
    stop: &dyn Fn() -> bool,
) {
    // Fails while the owner runs. Kept open to the end, so only one process cleans up here.
    let Ok(lock) = OpenOptions::new()
        .access_mode(GENERIC_READ.0 | DELETE.0)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(extended(&base.join(format!("{owner}.lock"))))
    else {
        return;
    };
    let Ok(lock_meta) = lock.metadata() else {
        return;
    };
    if lock_meta.file_attributes() & (FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_DIRECTORY.0)
        != 0
    {
        return;
    }
    let dir = base.join(owner);
    if is_real_dir(&dir) {
        for kind in [STAGE, VIEW] {
            remove_tree(&dir.join(kind), None, stop);
        }
        let Some(given) = read_given_files(&lock) else {
            return;
        };
        let last_given = lock_meta.modified().unwrap_or(now);
        let needed = !given.is_empty()
            && (now
                .duration_since(last_given)
                .is_ok_and(|age| age < KEEP_GIVEN_FILES)
                || last_given > now
                || is_on_clipboard(owner, clipboard));
        if !needed {
            remove_tree(&dir.join(CLIP), Some((&dir, &given)), stop);
            // A program can run for as long as Windows does, and need not keep the file open.
            if given.is_empty() || last_given < windows_started {
                remove_tree(&dir.join(OPEN), Some((&dir, &given)), stop);
            }
        }
        let _ = fs::remove_dir(extended(&dir));
    }
    if let Err(e) = fs::symlink_metadata(extended(&dir))
        && e.kind() == io::ErrorKind::NotFound
    {
        let _ = delete_by_handle(&lock);
    }
}

fn is_on_clipboard(owner: &str, clipboard: &dyn Fn() -> Option<Vec<WidePath>>) -> bool {
    // The name of an owner is unique, so it does not matter how the path to it is written.
    let part = format!("\\{owner}\\").to_lowercase();
    clipboard().is_none_or(|paths| {
        paths
            .iter()
            .any(|p| p.to_string_lossy().to_lowercase().contains(&part))
    })
}

fn read_given_files(lock: &File) -> Option<GivenFiles> {
    if lock.metadata().ok()?.len() > MAX_LIST_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    let mut reader = lock;
    reader.read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    // A line that was cut off by a crash matches no file, or is not a line.
    let parse = |line: &str| {
        let mut fields = line.split('\t');
        let path = fields.next()?.to_lowercase();
        let size = fields.next()?.parse().ok()?;
        let written = fields.next()?.parse().ok()?;
        let changed = fields.next()?.parse().ok()?;
        let state = FileState {
            size,
            written,
            changed,
        };
        // Not every file system has a change time. Without it, an edit could go unnoticed.
        (changed != 0).then_some((path, state))
    };
    Some(text.lines().filter_map(parse).collect())
}

fn extended(path: &Path) -> PathBuf {
    super::archive::path_to_extended(path)
}

/// True for a folder that is not a junction, symlink or any other reparse point.
fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(extended(path)).is_ok_and(|m| {
        let attrs = m.file_attributes();
        attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0 && attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
    })
}

/// Deletes the files below `root` that no program has open, and the folders that are empty then.
/// With `given`, a file must also still be exactly as listed there. Reparse points are neither
/// followed nor deleted. Returns whether nothing is left.
fn remove_tree(root: &Path, given: Option<(&Path, &GivenFiles)>, stop: &dyn Fn() -> bool) -> bool {
    if !is_real_dir(root) {
        return false;
    }
    // Not recursive: the depth is not in our hands, since programs can add folders.
    let mut dirs = vec![root.to_path_buf()];
    let mut next = 0;
    while next < dirs.len() {
        let Ok(entries) = fs::read_dir(extended(&dirs[next])) else {
            next += 1;
            continue;
        };
        for entry in entries.flatten() {
            if stop() {
                return false;
            }
            let path = dirs[next].join(entry.file_name());
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let attrs = meta.file_attributes();
            if attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                continue;
            }
            if attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
                dirs.push(path);
            } else {
                let _ = delete_unused_file(&path, given);
            }
        }
        next += 1;
    }
    for dir in dirs.iter().rev() {
        let _ = fs::remove_dir(extended(dir));
    }
    fs::symlink_metadata(extended(root)).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

/// The checks and the deletion use one handle, opened without sharing. So this fails if any
/// program has the file open, and the file that is deleted is the one that was checked.
fn delete_unused_file(path: &Path, given: Option<(&Path, &GivenFiles)>) -> io::Result<()> {
    let file = OpenOptions::new()
        .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(extended(path))?;
    let mut ours = file.metadata()?.file_attributes()
        & (FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_DIRECTORY.0)
        == 0;
    if let Some((dir, files)) = given {
        let state = file_state(&file)?;
        ours &= path
            .strip_prefix(dir)
            .is_ok_and(|rel| files.contains(&(rel.to_string_lossy().to_lowercase(), state)));
    }
    if !ours {
        return Err(io::Error::other("Not a file that LightCommander made."));
    }
    delete_by_handle(&file)
}

fn file_state(file: &File) -> io::Result<FileState> {
    let mut info = FILE_BASIC_INFO::default();
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileBasicInfo,
            (&raw mut info).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    }?;
    Ok(FileState {
        size: file.metadata()?.len(),
        written: info.LastWriteTime,
        changed: info.ChangeTime,
    })
}

fn delete_by_handle(file: &File) -> io::Result<()> {
    let how = FILE_DISPOSITION_INFO { DeleteFile: true };
    unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileDispositionInfo,
            (&raw const how).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    }?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "lc-arch-temp-{tag}-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn put(temp: &ArchiveTemp, dir: &Path, name: &str, data: &[u8]) -> PathBuf {
        let mut stage = temp.stage().unwrap();
        stage.file().unwrap().write_all(data).unwrap();
        let target = dir.join(name);
        temp.publish(stage, &target).unwrap();
        target
    }

    /// Waits until a write gets a later change time than `path` has. The clock behind it moves in
    /// steps of up to 16 ms, and an edit within the same step cannot be told from none.
    fn wait_for_later_change_time(path: &Path, root: &Path) {
        let changed = |p: &Path| file_state(&File::open(p).unwrap()).unwrap().changed;
        let (before, probe) = (changed(path), root.join("clock"));
        let started = std::time::Instant::now();
        loop {
            fs::write(&probe, b"x").unwrap();
            if changed(&probe) > before {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(10), "no later time");
            std::thread::sleep(Duration::from_millis(1));
        }
        fs::remove_file(&probe).unwrap();
    }

    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    /// Cleans up as a process that runs `days` later, on a Windows that started then or long ago.
    fn sweep_later(base: &Path, days: u32, restarted: bool, clipboard: Option<Vec<&Path>>) {
        let now = SystemTime::now() + DAY * days;
        let started = if restarted { now } else { UNIX_EPOCH };
        let paths = clipboard.map(|c| {
            c.iter()
                .map(|p| WidePath::from_os_str(p.as_os_str()))
                .collect::<Vec<_>>()
        });
        assert!(sweep_base(base, now, started, &|| paths.clone(), &|| false));
    }

    fn is_empty(base: &Path) -> bool {
        fs::read_dir(base).unwrap().next().is_none()
    }

    #[test]
    fn files_of_a_running_process_are_never_cleaned_up_by_another() {
        let root = test_root("alive");
        let base = root.join("base");
        let (a, b) = (
            ArchiveTemp::new(base.clone()),
            ArchiveTemp::new(base.clone()),
        );
        let view = put(&a, &a.view_dir(1).unwrap(), "v.txt", b"v");
        let clip = put(&a, &a.new_clip_dir().unwrap(), "c.txt", b"c");
        let own = put(&b, &b.view_dir(1).unwrap(), "v.txt", b"b");
        b.close();
        assert!(!own.exists());
        sweep_later(&base, 30, true, Some(vec![]));
        assert!(view.is_file() && clip.is_file());

        // Dropping it closes the lock file, as the end of the process does.
        drop(a);
        sweep_later(&base, 30, true, Some(vec![]));
        assert!(is_empty(&base));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn files_given_away_stay_while_something_can_use_them() {
        let root = test_root("given");
        let base = root.join("base");
        let temp = ArchiveTemp::new(base.clone());
        let view = put(&temp, &temp.view_dir(1).unwrap(), "v.txt", b"v");
        let clip = put(&temp, &temp.new_clip_dir().unwrap(), "c.txt", b"c");
        let open = put(&temp, &temp.open_dir(2).unwrap(), "o.txt", b"o");
        temp.close();
        assert!(!view.exists(), "only this process used it");
        assert!(temp.stage().is_err() && temp.view_dir(3).is_err());
        drop(temp);

        sweep_later(&base, 0, true, Some(vec![]));
        sweep_later(&base, 2, true, Some(vec![&clip]));
        sweep_later(&base, 2, true, None);
        assert!(clip.is_file() && open.is_file());
        // Windows still runs, so the program that was given the file can run too.
        sweep_later(&base, 2, false, Some(vec![]));
        assert!(!clip.exists() && open.is_file());

        let mut program = OpenOptions::new();
        let program = program.read(true).share_mode(7).open(&open).unwrap();
        sweep_later(&base, 2, true, Some(vec![]));
        assert!(open.is_file(), "a program has it open");
        drop(program);
        sweep_later(&base, 2, true, Some(vec![]));
        assert!(is_empty(&base));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn cleaning_up_deletes_only_what_was_made_here_and_follows_no_junction() {
        let root = test_root("foreign");
        let base = root.join("base");
        let outside = root.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("precious.txt"), b"p").unwrap();
        let junction = |link: &Path| {
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .args([link, &outside])
                .output()
                .unwrap();
            assert!(made.status.success());
        };

        let temp = ArchiveTemp::new(base.clone());
        let dir = temp.open_dir(1).unwrap();
        let edited = put(&temp, &dir, "edited.txt", b"before");
        let view_dir = temp.view_dir(2).unwrap();
        put(&temp, &view_dir, "v.txt", b"v");
        fs::write(&edited, b"hours of work").unwrap();
        fs::write(dir.join("saved as.txt"), b"more work").unwrap();
        junction(&dir.join("link"));
        junction(&view_dir.join("link"));
        // Things in the base folder that no lock file belongs to, or that only look like one.
        fs::create_dir(base.join("1-2-3")).unwrap();
        fs::write(base.join("1-2-3").join("x.txt"), b"x").unwrap();
        fs::write(base.join("notes.lock"), b"n").unwrap();
        junction(&base.join("4-5-6"));
        fs::write(base.join("4-5-6.lock"), b"open\\x\t1\t1\t1\n").unwrap();
        drop(temp);

        for _ in 0..2 {
            sweep_later(&base, 30, true, Some(vec![]));
        }
        assert_eq!(fs::read(&edited).unwrap(), b"hours of work");
        assert!(dir.join("saved as.txt").is_file());
        assert!(outside.join("precious.txt").is_file());
        assert!(!view_dir.join("v.txt").exists());
        assert!(base.join("1-2-3").join("x.txt").is_file());
        assert!(base.join("notes.lock").is_file());

        // The whole folder can be a link too.
        let linked = root.join("linked");
        junction(&linked);
        fs::write(outside.join("7-8-9.lock"), b"").unwrap();
        sweep_later(&linked, 30, true, Some(vec![]));
        assert!(outside.join("7-8-9.lock").is_file());
        assert!(ArchiveTemp::new(linked).stage().is_err());
        fs::remove_dir_all(&root).unwrap();
        assert!(!outside.exists());
    }

    #[test]
    fn a_file_is_kept_if_it_was_edited_or_may_have_been() {
        let root = test_root("edited");
        let base = root.join("base");
        let temp = ArchiveTemp::new(base.clone());
        let dir = temp.open_dir(1).unwrap();
        let edited = put(&temp, &dir, "edited.txt", b"before");
        let same = put(&temp, &dir, "same.txt", b"before");
        // As after a crash between moving the file and listing it.
        let unlisted = dir.join("unlisted.txt");
        fs::write(&unlisted, b"before").unwrap();
        assert_eq!(fs::read(&same).unwrap(), b"before");

        // The same size, and the write time set back, as some editors and sync tools do.
        wait_for_later_change_time(&edited, &root);
        let written = fs::metadata(&edited).unwrap().modified().unwrap();
        let mut file = OpenOptions::new().write(true).open(&edited).unwrap();
        file.write_all(b"after!").unwrap();
        file.set_modified(written).unwrap();
        drop(file);
        assert_eq!(fs::metadata(&edited).unwrap().modified().unwrap(), written);
        drop(temp);

        sweep_later(&base, 30, true, Some(vec![]));
        assert_eq!(fs::read(&edited).unwrap(), b"after!");
        assert!(unlisted.is_file());
        assert!(!same.exists(), "reading a file is no reason to keep it");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_file_without_a_known_change_time_is_not_in_the_list() {
        let root = test_root("list");
        let path = root.join("list");
        fs::write(
            &path,
            b"open\\A\t1\t2\t3\nopen\\b\t1\t2\t0\nopen\\c\t1\t2\nopen\\d\t1",
        )
        .unwrap();
        let state = FileState {
            size: 1,
            written: 2,
            changed: 3,
        };
        let listed = read_given_files(&File::open(&path).unwrap()).unwrap();
        assert_eq!(listed, HashSet::from([("open\\a".to_string(), state)]));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn quick_look_files_are_bounded_but_the_last_two_stay() {
        let root = test_root("trim");
        let temp = ArchiveTemp::new(root.join("base"));
        let dirs: Vec<PathBuf> = (0..4).map(|key| temp.view_dir(key).unwrap()).collect();
        for dir in &dirs[..3] {
            put(&temp, dir, "v.txt", b"0123456789");
            temp.trim_views(dir, 10, 25);
        }
        assert!(!dirs[0].exists() && dirs[1].exists() && dirs[2].exists());
        // Stepping back makes it the last one used.
        temp.trim_views(&dirs[1], 10, 25);
        put(&temp, &dirs[3], "v.txt", b"0123456789");
        temp.trim_views(&dirs[3], 1000, 25);
        assert!(dirs[1].exists() && !dirs[2].exists() && dirs[3].exists());
        temp.close();
        assert!(is_empty_or_gone(&root.join("base")));
        fs::remove_dir_all(&root).unwrap();
    }

    fn is_empty_or_gone(base: &Path) -> bool {
        !base.exists() || is_empty(base)
    }
}
