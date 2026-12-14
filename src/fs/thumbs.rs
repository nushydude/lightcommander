use crate::model::location::WidePath;
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeLinear, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::Storage::FileSystem::{
    GetFileAttributesExW, GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::PCWSTR;

pub const THUMB_EDGE: u32 = 96;
pub const THUMB_SLOT_CAP: usize = 48;
pub const MAX_THUMB_FILE_BYTES: u64 = 32 * 1024 * 1024;
pub const CLOUD_OR_OFFLINE_ATTRS: u32 = 0x1000 | 0x0004_0000 | 0x0040_0000;

pub fn is_cloud_or_offline_attrs(attrs: u32) -> bool {
    (attrs & CLOUD_OR_OFFLINE_ATTRS) != 0
}

const RASTER_EXTS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "bmp", "tif", "tiff", "webp", "heic", "heif", "avif",
];

#[derive(Clone, Debug)]
pub struct ThumbBitmap {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Raster formats WIC can scale without a shell thumbnail handler.
/// RAW, SVG, and JXL stay on the generic icon so a folder of camera files cannot stall the UI.
pub fn is_raster_thumbnail_ext(ext: &str) -> bool {
    let clean = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    RASTER_EXTS.iter().any(|e| clean == *e)
}

pub fn thumbnail_candidate(ext: &str, file_bytes: u64) -> bool {
    is_raster_thumbnail_ext(ext) && file_bytes > 0 && file_bytes <= MAX_THUMB_FILE_BYTES
}

pub fn fit_edge(width: u32, height: u32, edge: u32) -> (u32, u32) {
    let edge = edge.max(1);
    if width == 0 || height == 0 {
        return (edge, edge);
    }
    let w = width as f64;
    let h = height as f64;
    let scale = (edge as f64 / w).min(edge as f64 / h).min(1.0);
    let out_w = ((w * scale).round() as u32).clamp(1, edge);
    let out_h = ((h * scale).round() as u32).clamp(1, edge);
    (out_w, out_h)
}

pub fn create_wic_factory() -> Result<IWICImagingFactory, String> {
    unsafe {
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("WIC factory: {e}"))
    }
}

/// Decode a scaled thumbnail. The caller must already be in a COM apartment.
/// Returns `Ok(None)` when the file is not a bounded raster candidate.
#[cfg_attr(not(test), allow(dead_code))]
pub fn decode_thumbnail(path: &WidePath) -> Result<Option<ThumbBitmap>, String> {
    let factory = create_wic_factory()?;
    decode_thumbnail_with_factory(&factory, path)
}

pub fn decode_thumbnail_with_factory(
    factory: &IWICImagingFactory,
    path: &WidePath,
) -> Result<Option<ThumbBitmap>, String> {
    let ext = path_ext(path);
    let Some(bytes) = file_size(path) else {
        return Ok(None);
    };
    if !thumbnail_candidate(&ext, bytes) {
        return Ok(None);
    }
    let wide = path.to_extended_wide_z();
    let decoder = unsafe {
        factory
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .map_err(|e| format!("WIC decode: {e}"))?
    };
    let frame = unsafe { decoder.GetFrame(0).map_err(|e| format!("WIC frame: {e}"))? };
    let mut src_w = 0u32;
    let mut src_h = 0u32;
    unsafe {
        frame
            .GetSize(&mut src_w, &mut src_h)
            .map_err(|e| format!("WIC size: {e}"))?;
    }
    let (dst_w, dst_h) = fit_edge(src_w, src_h, THUMB_EDGE);
    let scaler = unsafe {
        factory
            .CreateBitmapScaler()
            .map_err(|e| format!("WIC scaler: {e}"))?
    };
    unsafe {
        scaler
            .Initialize(&frame, dst_w, dst_h, WICBitmapInterpolationModeLinear)
            .map_err(|e| format!("WIC scale: {e}"))?;
    }
    let converter = unsafe {
        factory
            .CreateFormatConverter()
            .map_err(|e| format!("WIC converter: {e}"))?
    };
    unsafe {
        converter
            .Initialize(
                &scaler,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|e| format!("WIC convert: {e}"))?;
    }
    let stride = dst_w.saturating_mul(4);
    let len = (stride as usize).saturating_mul(dst_h as usize);
    let max = (THUMB_EDGE as usize) * (THUMB_EDGE as usize) * 4;
    if dst_w == 0 || dst_h == 0 || dst_w > THUMB_EDGE || dst_h > THUMB_EDGE || len > max {
        return Err("Thumbnail exceeded the memory cap.".to_string());
    }
    let mut bgra = vec![0u8; len];
    unsafe {
        converter
            .CopyPixels(std::ptr::null(), stride, &mut bgra)
            .map_err(|e| format!("WIC copy: {e}"))?;
    }
    Ok(Some(ThumbBitmap {
        width: dst_w,
        height: dst_h,
        bgra,
    }))
}

fn path_ext(path: &WidePath) -> String {
    let name = path.file_name_u16();
    let text = String::from_utf16_lossy(name);
    text.rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default()
}

fn file_size(path: &WidePath) -> Option<u64> {
    let wide = path.to_extended_wide_z();
    let mut data = WIN32_FILE_ATTRIBUTE_DATA::default();
    let ok = unsafe {
        GetFileAttributesExW(
            PCWSTR(wide.as_ptr()),
            GetFileExInfoStandard,
            &mut data as *mut _ as *mut _,
        )
        .is_ok()
    };
    if !ok {
        return None;
    }
    if (data.dwFileAttributes & 0x10) != 0 || is_cloud_or_offline_attrs(data.dwFileAttributes) {
        return None;
    }
    Some(((data.nFileSizeHigh as u64) << 32) | data.nFileSizeLow as u64)
}

#[derive(Clone, Debug)]
struct Slot {
    key: String,
    index: i32,
    stamp: u64,
}

/// Fixed image-list slots. Evicts the least recently used key and never grows.
#[derive(Clone, Debug)]
pub struct ThumbSlotTable {
    first_index: i32,
    next_stamp: u64,
    slots: Vec<Option<Slot>>,
}

impl ThumbSlotTable {
    pub fn new(cap: usize, first_index: i32) -> Self {
        Self {
            first_index,
            next_stamp: 1,
            slots: (0..cap).map(|_| None).collect(),
        }
    }

    pub fn lookup(&mut self, key: &str) -> Option<i32> {
        let stamp = self.bump();
        let slot = self.slots.iter_mut().find(|s| {
            s.as_ref()
                .is_some_and(|slot| slot.key.eq_ignore_ascii_case(key))
        })?;
        if let Some(slot) = slot.as_mut() {
            slot.stamp = stamp;
            return Some(slot.index);
        }
        None
    }

    /// Returns the image-list index and whether an older key was evicted.
    pub fn insert(&mut self, key: String) -> i32 {
        if self.slots.is_empty() {
            return self.first_index;
        }
        if let Some(idx) = self.lookup(&key) {
            return idx;
        }
        let stamp = self.bump();
        if let Some((pos, empty)) = self.slots.iter_mut().enumerate().find(|(_, s)| s.is_none()) {
            let index = self.first_index + pos as i32;
            *empty = Some(Slot { key, index, stamp });
            return index;
        }
        let (pos, _) = self
            .slots
            .iter()
            .enumerate()
            .min_by_key(|(_, s)| s.as_ref().map(|slot| slot.stamp).unwrap_or(0))
            .unwrap_or((0, &None));
        let index = self.first_index + pos as i32;
        self.slots[pos] = Some(Slot { key, index, stamp });
        index
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.slots.iter().filter(|s| s.is_some()).count()
    }

    fn bump(&mut self) -> u64 {
        let stamp = self.next_stamp;
        self.next_stamp = self.next_stamp.saturating_add(1);
        stamp
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn candidates_reject_raw_svg_and_oversized_files() {
        assert!(thumbnail_candidate("png", 1024));
        assert!(thumbnail_candidate(".JPEG", 1024));
        assert!(!thumbnail_candidate("cr2", 1024));
        assert!(!thumbnail_candidate("svg", 1024));
        assert!(!thumbnail_candidate("jxl", 1024));
        assert!(!thumbnail_candidate("txt", 1024));
        assert!(!thumbnail_candidate("png", 0));
        assert!(!thumbnail_candidate("png", MAX_THUMB_FILE_BYTES + 1));
    }

    #[test]
    fn fit_edge_never_exceeds_the_cap_or_upscales() {
        assert_eq!(fit_edge(800, 400, 96), (96, 48));
        assert_eq!(fit_edge(40, 20, 96), (40, 20));
        assert_eq!(fit_edge(0, 10, 96), (96, 96));
        let (w, h) = fit_edge(u32::MAX, u32::MAX, THUMB_EDGE);
        assert!(w <= THUMB_EDGE && h <= THUMB_EDGE);
    }

    #[test]
    fn slot_table_reuses_and_evicts_within_the_cap() {
        let mut table = ThumbSlotTable::new(2, 10);
        assert_eq!(table.insert("a".into()), 10);
        assert_eq!(table.insert("b".into()), 11);
        assert_eq!(table.lookup("a"), Some(10));
        let evicted = table.insert("c".into());
        assert_eq!(evicted, 11);
        assert_eq!(table.len(), 2);
        assert!(table.lookup("b").is_none());
        assert_eq!(table.lookup("a"), Some(10));
        assert_eq!(table.insert("a".into()), 10);
    }

    #[test]
    fn wic_decode_of_a_tiny_png_stays_inside_the_byte_cap() {
        let _com = ComGuard::enter();
        let dir = std::env::temp_dir().join(format!("lc-thumb-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("pixel.png");
        {
            let mut f = std::fs::File::create(&path).unwrap();
            f.write_all(TINY_PNG).unwrap();
        }
        let wp = WidePath::from_os_str(path.as_os_str());
        let bmp = decode_thumbnail(&wp).unwrap().expect("png decoded");
        assert!(bmp.width >= 1 && bmp.width <= THUMB_EDGE);
        assert!(bmp.height >= 1 && bmp.height <= THUMB_EDGE);
        assert_eq!(bmp.bgra.len(), (bmp.width * bmp.height * 4) as usize);
        assert!(bmp.bgra.len() <= (THUMB_EDGE * THUMB_EDGE * 4) as usize);
        let huge = dir.join("notes.txt");
        std::fs::write(&huge, b"hello").unwrap();
        let skipped = decode_thumbnail(&WidePath::from_os_str(huge.as_os_str())).unwrap();
        assert!(skipped.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cloud_and_offline_attributes_are_detected() {
        assert!(!is_cloud_or_offline_attrs(0));
        assert!(!is_cloud_or_offline_attrs(0x20));
        assert!(is_cloud_or_offline_attrs(0x1000));
        assert!(is_cloud_or_offline_attrs(0x0004_0000));
        assert!(is_cloud_or_offline_attrs(0x0040_0000));
    }

    struct ComGuard(bool);
    impl ComGuard {
        fn enter() -> Self {
            let ok = unsafe {
                windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
                )
            }
            .is_ok();
            Self(ok)
        }
    }
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe {
                    windows::Win32::System::Com::CoUninitialize();
                }
            }
        }
    }

    // 1x1 red PNG.
    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x00, 0x03, 0x00, 0x01, 0x00, 0x05, 0xFE, 0x02, 0xFE, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
}
