use crate::model::location::WidePath;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HWND};
use windows::Win32::System::Com::{IDataObject, TYMED_HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::{
    DROPEFFECT_COPY, DROPEFFECT_MOVE, OleGetClipboard, ReleaseStgMedium,
};
use windows::Win32::UI::Shell::{
    CFSTR_PASTESUCCEEDED, CFSTR_PERFORMEDDROPEFFECT, CFSTR_PREFERREDDROPEFFECT, DROPFILES,
    DragQueryFileW, HDROP,
};

const CF_HDROP_ID: u32 = 15;
const CF_UNICODETEXT_ID: u32 = 13;

#[derive(Clone, Debug)]
pub struct ClipboardFiles {
    pub paths: Vec<WidePath>,
    pub is_move: bool,
    pub data_object: Option<IDataObject>,
}

pub fn has_clipboard_files() -> bool {
    unsafe { IsClipboardFormatAvailable(CF_HDROP_ID).is_ok() }
}

fn open_clipboard_retry(owner: HWND) -> std::result::Result<(), String> {
    for attempt in 0..8 {
        match unsafe { OpenClipboard(Some(owner)) } {
            Ok(()) => return Ok(()),
            Err(e) if attempt == 7 => return Err(format!("OpenClipboard: {}", e.message())),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
        }
    }
    Err("OpenClipboard failed".to_string())
}

pub fn write_clipboard_files(owner: HWND, paths: &[WidePath], is_cut: bool) -> Result<(), String> {
    if paths.is_empty() {
        return Err("No items selected.".to_string());
    }
    let mut wide_list: Vec<u16> = Vec::new();
    for p in paths {
        wide_list.extend_from_slice(p.as_slice());
        wide_list.push(0);
    }
    wide_list.push(0); // double-NUL

    let drop_size = std::mem::size_of::<DROPFILES>();
    let total_bytes = drop_size + wide_list.len() * 2;

    open_clipboard_retry(owner)?;
    unsafe {
        let _ = EmptyClipboard();

        let h_drop = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total_bytes).map_err(|e| {
            let _ = CloseClipboard();
            format!("GlobalAlloc HDROP: {}", e.message())
        })?;
        let ptr = GlobalLock(h_drop) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(Some(h_drop));
            let _ = CloseClipboard();
            return Err("GlobalLock HDROP failed".to_string());
        }
        let df = DROPFILES {
            pFiles: drop_size as u32,
            pt: Default::default(),
            fNC: false.into(),
            fWide: true.into(),
        };
        std::ptr::copy_nonoverlapping(&df as *const _ as *const u8, ptr, drop_size);
        std::ptr::copy_nonoverlapping(
            wide_list.as_ptr() as *const u8,
            ptr.add(drop_size),
            wide_list.len() * 2,
        );
        let _ = GlobalUnlock(h_drop);
        if let Err(e) = SetClipboardData(CF_HDROP_ID, Some(HANDLE(h_drop.0))) {
            let _ = GlobalFree(Some(h_drop));
            let _ = CloseClipboard();
            return Err(format!("SetClipboardData CF_HDROP: {}", e.message()));
        }

        let fmt_pref = RegisterClipboardFormatW(CFSTR_PREFERREDDROPEFFECT);
        if fmt_pref != 0
            && let Ok(h_eff) = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, 4)
        {
            let eptr = GlobalLock(h_eff) as *mut u32;
            if eptr.is_null() {
                let _ = GlobalFree(Some(h_eff));
            } else {
                *eptr = if is_cut {
                    DROPEFFECT_MOVE.0
                } else {
                    DROPEFFECT_COPY.0
                };
                let _ = GlobalUnlock(h_eff);
                if SetClipboardData(fmt_pref, Some(HANDLE(h_eff.0))).is_err() {
                    let _ = GlobalFree(Some(h_eff));
                }
            }
        }
        let _ = CloseClipboard();
    }
    Ok(())
}

/// Write UTF-16 text to the Windows clipboard with transient-contention retry.
pub fn copy_unicode_text_to_clipboard(owner: HWND, text: &str) -> Result<(), String> {
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    let bytes = wide.len() * std::mem::size_of::<u16>();

    open_clipboard_retry(owner)?;
    unsafe {
        let _ = EmptyClipboard();
        let h_mem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes).map_err(|e| {
            let _ = CloseClipboard();
            format!("GlobalAlloc CF_UNICODETEXT: {}", e.message())
        })?;
        let ptr = GlobalLock(h_mem) as *mut u16;
        if ptr.is_null() {
            let _ = GlobalFree(Some(h_mem));
            let _ = CloseClipboard();
            return Err("GlobalLock CF_UNICODETEXT failed".to_string());
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(h_mem);
        if let Err(e) = SetClipboardData(CF_UNICODETEXT_ID, Some(HANDLE(h_mem.0))) {
            let _ = GlobalFree(Some(h_mem));
            let _ = CloseClipboard();
            return Err(format!("SetClipboardData CF_UNICODETEXT: {}", e.message()));
        }
        let _ = CloseClipboard();
    }
    Ok(())
}

/// The files on the clipboard, which must be open. `None` if they cannot be read.
fn open_clipboard_paths() -> Option<Vec<WidePath>> {
    let mut paths = Vec::new();
    unsafe {
        let hdrop = HDROP(GetClipboardData(CF_HDROP_ID).ok()?.0);
        let count = DragQueryFileW(hdrop, u32::MAX, None);
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, None);
            if len > 0 {
                let mut buf = vec![0u16; len as usize + 1];
                let got = DragQueryFileW(hdrop, i, Some(&mut buf));
                if got > 0 {
                    paths.push(WidePath::from_slice(&buf[..got as usize]));
                }
            }
        }
    }
    Some(paths)
}

/// Only the paths of the files on the clipboard, or `None` if they cannot be read. This waits for
/// the program that put them there, so call it on a thread that nothing else needs.
pub fn read_clipboard_paths() -> Option<Vec<WidePath>> {
    if !has_clipboard_files() {
        return Some(Vec::new());
    }
    open_clipboard_retry(HWND::default()).ok()?;
    let paths = open_clipboard_paths();
    unsafe {
        let _ = CloseClipboard();
    }
    paths
}

pub fn read_clipboard_files(owner: HWND) -> Option<ClipboardFiles> {
    if !has_clipboard_files() {
        return None;
    }
    let data_obj = unsafe { OleGetClipboard().ok() };
    let fmt_pref = unsafe { RegisterClipboardFormatW(CFSTR_PREFERREDDROPEFFECT) };

    if open_clipboard_retry(owner).is_err() {
        return None;
    }
    unsafe {
        let paths = open_clipboard_paths().unwrap_or_default();

        let mut is_move = false;
        if fmt_pref != 0
            && let Ok(h_eff) = GetClipboardData(fmt_pref)
        {
            let hg = windows::Win32::Foundation::HGLOBAL(h_eff.0);
            if GlobalSize(hg) >= 4 {
                let ptr = GlobalLock(hg) as *const u32;
                if !ptr.is_null() {
                    let eff = *ptr;
                    is_move = (eff & DROPEFFECT_MOVE.0) != 0 && (eff & DROPEFFECT_COPY.0) == 0;
                    let _ = GlobalUnlock(hg);
                }
            }
        }
        let _ = CloseClipboard();
        if paths.is_empty() {
            None
        } else {
            Some(ClipboardFiles {
                paths,
                is_move,
                data_object: data_obj,
            })
        }
    }
}

/// Notify an OLE clipboard source (e.g. Explorer) of the performed move effect so it doesn't issue a second deletion.
pub fn notify_ole_paste_succeeded(data_obj: &IDataObject, effect: u32) {
    use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, STGMEDIUM};
    for cf_name in [CFSTR_PERFORMEDDROPEFFECT, CFSTR_PASTESUCCEEDED] {
        let cf = unsafe { RegisterClipboardFormatW(cf_name) };
        if cf == 0 {
            continue;
        }
        let fe = FORMATETC {
            cfFormat: cf as u16,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        if let Ok(hg) = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, 4) } {
            unsafe {
                let ptr = GlobalLock(hg) as *mut u32;
                if !ptr.is_null() {
                    *ptr = effect;
                    let _ = GlobalUnlock(hg);
                }
                let mut med = STGMEDIUM {
                    tymed: TYMED_HGLOBAL.0 as u32,
                    u: windows::Win32::System::Com::STGMEDIUM_0 { hGlobal: hg },
                    pUnkForRelease: std::mem::ManuallyDrop::new(None),
                };
                if data_obj.SetData(&fe, &med, true).is_err() {
                    ReleaseStgMedium(&mut med);
                }
            }
        }
    }
}

/// Validate paste / drop sources against destination to prevent self-moves and descendant loops (SPEC §4).
pub fn validate_transfer_targets(
    sources: &[WidePath],
    dest: &WidePath,
    is_move: bool,
) -> Result<bool, String> {
    if sources.is_empty() {
        return Err("No source paths.".to_string());
    }
    let mut same_parent_copy = false;
    for src in sources {
        if dest.is_same_or_descendant_of(src) {
            return Err("Cannot copy or move a folder into itself or a subfolder.".to_string());
        }
        if src.parent().as_ref() == Some(dest) {
            if is_move {
                return Err("Source and destination folders are the same.".to_string());
            } else {
                same_parent_copy = true;
            }
        }
    }
    Ok(same_parent_copy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_transfer_targets_rules() {
        let dir_a = WidePath::from_str_lossless(r"C:\Temp\DirA");
        let sub_a = WidePath::from_str_lossless(r"C:\Temp\DirA\Sub");
        let item_a = WidePath::from_str_lossless(r"C:\Temp\DirA\file.txt");
        let dir_b = WidePath::from_str_lossless(r"C:\Temp\DirB");

        // Self / descendant blocked for both copy and move
        assert!(validate_transfer_targets(std::slice::from_ref(&dir_a), &dir_a, true).is_err());
        assert!(validate_transfer_targets(std::slice::from_ref(&dir_a), &sub_a, false).is_err());

        // Same-parent move rejected, same-parent copy allowed with rename_on_collision=true
        assert!(validate_transfer_targets(std::slice::from_ref(&item_a), &dir_a, true).is_err());
        assert_eq!(
            validate_transfer_targets(std::slice::from_ref(&item_a), &dir_a, false),
            Ok(true)
        );

        // Distinct parent returns Ok(false)
        assert_eq!(
            validate_transfer_targets(&[item_a], &dir_b, true),
            Ok(false)
        );
    }

    static CLIPBOARD_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn clipboard_copy_and_cut_round_trip() {
        let _guard = CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard};

        let p1 = WidePath::from_str_lossless(r"C:\Temp\alpha file.txt");
        let p2 = WidePath::from_str_lossless(r"C:\Temp\日本語 & notes.md");

        // Copy round-trip
        write_clipboard_files(HWND::default(), &[p1.clone(), p2.clone()], false).unwrap();
        assert!(has_clipboard_files());
        let read_copy = read_clipboard_files(HWND::default()).expect("clipboard copy");
        assert!(!read_copy.is_move);
        assert_eq!(read_copy.paths, vec![p1.clone(), p2]);

        // Cut round-trip
        write_clipboard_files(HWND::default(), std::slice::from_ref(&p1), true).unwrap();
        let read_cut = read_clipboard_files(HWND::default()).expect("clipboard cut");
        assert!(read_cut.is_move);
        assert_eq!(read_cut.paths, vec![p1]);

        unsafe {
            if OpenClipboard(None).is_ok() {
                let _ = EmptyClipboard();
                let _ = CloseClipboard();
            }
        }
    }

    #[test]
    fn unicode_text_clipboard_round_trip() {
        let _guard = CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        use windows::Win32::Foundation::HGLOBAL;
        use windows::Win32::System::DataExchange::{
            CloseClipboard, EmptyClipboard, GetClipboardData,
        };

        let sample = "C:\\Temp\\日本語 & notes.txt";
        copy_unicode_text_to_clipboard(HWND::default(), sample).expect("copy text");

        unsafe {
            open_clipboard_retry(HWND::default()).expect("open clipboard");
            let h = GetClipboardData(CF_UNICODETEXT_ID).expect("CF_UNICODETEXT");
            let hg = HGLOBAL(h.0);
            let ptr = GlobalLock(hg) as *const u16;
            assert!(!ptr.is_null());
            let mut len = 0usize;
            while *ptr.add(len) != 0 {
                len += 1;
            }
            let got = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
            let _ = GlobalUnlock(hg);
            let _ = EmptyClipboard();
            let _ = CloseClipboard();
            assert_eq!(got, sample);
        }
    }
}
