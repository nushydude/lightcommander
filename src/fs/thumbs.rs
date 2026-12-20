use crate::model::location::WidePath;
use crate::shell::file_ops::strip_extended_prefix_string;
use windows::Win32::Foundation::{GENERIC_READ, SIZE};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDIBits, GetObjectW, HBITMAP, HGDIOBJ,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapFrameDecode,
    IWICBitmapSource, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapInterpolationModeLinear, WICBitmapPaletteTypeCustom, WICBitmapTransformFlipHorizontal,
    WICBitmapTransformFlipVertical, WICBitmapTransformOptions, WICBitmapTransformRotate90,
    WICBitmapTransformRotate180, WICBitmapTransformRotate270, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::Storage::FileSystem::{
    GetFileAttributesExW, GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA,
};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::{VT_I2, VT_I4, VT_UI2, VT_UI4};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_INCACHEONLY, SIIGBF_RESIZETOFIT,
    SIIGBF_THUMBNAILONLY,
};
use windows::core::{Interface, PCWSTR};

pub const THUMB_EDGE: u32 = 128;
pub const THUMB_SLOT_CAP: usize = 256;
pub const MAX_THUMB_FILE_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_SHELL_THUMB_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const CLOUD_OR_OFFLINE_ATTRS: u32 = 0x1000 | 0x0004_0000 | 0x0040_0000;

pub fn is_cloud_or_offline_attrs(attrs: u32) -> bool {
    (attrs & CLOUD_OR_OFFLINE_ATTRS) != 0
}

const RASTER_EXTS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "bmp", "tif", "tiff", "webp", "heic", "heif", "avif",
];

const SHELL_EXTRA_EXTS: &[&str] = &[
    "mp4", "mkv", "mov", "avi", "wmv", "webm", "m4v", "pdf", "svg", "ico",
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

pub fn shell_thumbnail_candidate(ext: &str, file_bytes: u64) -> bool {
    if file_bytes == 0 {
        return false;
    }
    if is_raster_thumbnail_ext(ext) {
        return file_bytes <= MAX_THUMB_FILE_BYTES;
    }
    let clean = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    file_bytes <= MAX_SHELL_THUMB_FILE_BYTES && SHELL_EXTRA_EXTS.iter().any(|e| clean == *e)
}

pub fn fit_edge(width: u32, height: u32, edge: u32) -> (u32, u32) {
    fit_bounds(width, height, edge, edge)
}

pub fn fit_bounds(width: u32, height: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let max_w = max_w.max(1);
    let max_h = max_h.max(1);
    if width == 0 || height == 0 {
        return (max_w, max_h);
    }
    let w = width as f64;
    let h = height as f64;
    let scale = (max_w as f64 / w).min(max_h as f64 / h).min(1.0);
    let out_w = ((w * scale).round() as u32).clamp(1, max_w);
    let out_h = ((h * scale).round() as u32).clamp(1, max_h);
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
    decode_thumbnail_with_factory_edge(factory, path, THUMB_EDGE)
}

pub fn decode_thumbnail_with_factory_edge(
    factory: &IWICImagingFactory,
    path: &WidePath,
    edge: u32,
) -> Result<Option<ThumbBitmap>, String> {
    let ext = path_ext(path);
    let Some(bytes) = file_size(path) else {
        return Ok(None);
    };
    if !thumbnail_candidate(&ext, bytes) {
        return Ok(None);
    }
    decode_image_preview_with_factory(factory, path, edge, edge)
        .map(|opt| opt.map(|(bmp, _, _)| bmp))
}

pub fn decode_image_preview_with_factory(
    factory: &IWICImagingFactory,
    path: &WidePath,
    max_w: u32,
    max_h: u32,
) -> Result<Option<(ThumbBitmap, u32, u32)>, String> {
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
    const MAX_PREVIEW_DIM: u32 = 32_768;
    const MAX_PREVIEW_PIXELS: u64 = 100_000_000;
    let frame = unsafe { decoder.GetFrame(0).map_err(|e| format!("WIC frame: {e}"))? };
    let mut raw_w = 0u32;
    let mut raw_h = 0u32;
    unsafe {
        frame
            .GetSize(&mut raw_w, &mut raw_h)
            .map_err(|e| format!("WIC size: {e}"))?;
    }
    if raw_w == 0
        || raw_h == 0
        || raw_w > MAX_PREVIEW_DIM
        || raw_h > MAX_PREVIEW_DIM
        || (raw_w as u64).saturating_mul(raw_h as u64) > MAX_PREVIEW_PIXELS
    {
        return Ok(None);
    }
    let source: IWICBitmapSource = apply_exif_orientation(factory, &frame)?;
    let mut src_w = 0u32;
    let mut src_h = 0u32;
    unsafe {
        source
            .GetSize(&mut src_w, &mut src_h)
            .map_err(|e| format!("WIC size: {e}"))?;
    }
    let (dst_w, dst_h) = fit_bounds(src_w, src_h, max_w, max_h);
    let scaler = unsafe {
        factory
            .CreateBitmapScaler()
            .map_err(|e| format!("WIC scaler: {e}"))?
    };
    unsafe {
        scaler
            .Initialize(&source, dst_w, dst_h, WICBitmapInterpolationModeLinear)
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
    let max = (max_w.max(1) as usize)
        .saturating_mul(max_h.max(1) as usize)
        .saturating_mul(4);
    if dst_w == 0 || dst_h == 0 || dst_w > max_w || dst_h > max_h || len > max {
        return Err("Preview exceeded the memory cap.".to_string());
    }
    let mut bgra = vec![0u8; len];
    unsafe {
        converter
            .CopyPixels(std::ptr::null(), stride, &mut bgra)
            .map_err(|e| format!("WIC copy: {e}"))?;
    }
    Ok(Some((
        ThumbBitmap {
            width: dst_w,
            height: dst_h,
            bgra,
        },
        src_w,
        src_h,
    )))
}

struct PropVariantGuard(PROPVARIANT);
impl Drop for PropVariantGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = PropVariantClear(&mut self.0);
        }
    }
}

/// Map EXIF Orientation tag (1..=8) to WIC flip/rotate transform options.
pub fn exif_orientation_to_wic_transform(orientation: u16) -> Option<WICBitmapTransformOptions> {
    match orientation {
        2 => Some(WICBitmapTransformFlipHorizontal),
        3 => Some(WICBitmapTransformRotate180),
        4 => Some(WICBitmapTransformFlipVertical),
        5 => Some(WICBitmapTransformOptions(
            WICBitmapTransformRotate90.0 | WICBitmapTransformFlipHorizontal.0,
        )),
        6 => Some(WICBitmapTransformRotate90),
        7 => Some(WICBitmapTransformOptions(
            WICBitmapTransformRotate270.0 | WICBitmapTransformFlipHorizontal.0,
        )),
        8 => Some(WICBitmapTransformRotate270),
        _ => None,
    }
}

fn read_exif_orientation(frame: &IWICBitmapFrameDecode) -> Option<u16> {
    let reader = unsafe { frame.GetMetadataQueryReader().ok()? };
    const QUERIES: &[&str] = &["/app1/ifd/{ushort=274}\0", "/ifd/{ushort=274}\0"];
    for q in QUERIES {
        let wide: Vec<u16> = q.encode_utf16().collect();
        let mut guard = PropVariantGuard(PROPVARIANT::default());
        if unsafe { reader.GetMetadataByName(PCWSTR(wide.as_ptr()), &mut guard.0) }.is_ok() {
            let val = unsafe {
                let inner = &*guard.0.Anonymous.Anonymous;
                match inner.vt {
                    VT_UI2 => Some(inner.Anonymous.uiVal),
                    VT_UI4 => u16::try_from(inner.Anonymous.ulVal).ok(),
                    VT_I2 => u16::try_from(inner.Anonymous.iVal).ok(),
                    VT_I4 => u16::try_from(inner.Anonymous.lVal).ok(),
                    _ => None,
                }
            };
            if let Some(orient) = val {
                return Some(orient);
            }
        }
    }
    None
}

fn apply_exif_orientation(
    factory: &IWICImagingFactory,
    frame: &IWICBitmapFrameDecode,
) -> Result<IWICBitmapSource, String> {
    if let Some(orient) = read_exif_orientation(frame)
        && let Some(opts) = exif_orientation_to_wic_transform(orient)
        && let Ok(rotator) = unsafe { factory.CreateBitmapFlipRotator() }
        && unsafe { rotator.Initialize(frame, opts) }.is_ok()
    {
        return rotator
            .cast::<IWICBitmapSource>()
            .map_err(|e| format!("WIC rotator cast: {e}"));
    }
    frame
        .cast::<IWICBitmapSource>()
        .map_err(|e| format!("WIC frame cast: {e}"))
}

struct OwnedHbitmap(HBITMAP);
impl Drop for OwnedHbitmap {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0.0));
            }
        }
    }
}

pub fn fix_zero_alpha_bgra(bgra: &mut [u8]) {
    if bgra.len() < 4 {
        return;
    }
    let any_nonzero = bgra.as_chunks::<4>().0.iter().any(|px| px[3] != 0);
    if !any_nonzero {
        for px in bgra.as_chunks_mut::<4>().0 {
            px[3] = 0xFF;
        }
    }
}

pub fn downscale_bgra(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return Vec::new();
    }
    if sw == dw && sh == dh {
        return src.to_vec();
    }
    let mut out = vec![0u8; (dw as usize) * (dh as usize) * 4];
    for dy in 0..dh {
        let sy0 = (dy as u64 * sh as u64 / dh as u64) as u32;
        let sy1 = (((dy as u64 + 1) * sh as u64).div_ceil(dh as u64) as u32)
            .max(sy0 + 1)
            .min(sh);
        for dx in 0..dw {
            let sx0 = (dx as u64 * sw as u64 / dw as u64) as u32;
            let sx1 = (((dx as u64 + 1) * sw as u64).div_ceil(dw as u64) as u32)
                .max(sx0 + 1)
                .min(sw);
            let mut b_sum = 0u64;
            let mut g_sum = 0u64;
            let mut r_sum = 0u64;
            let mut a_sum = 0u64;
            let mut count = 0u64;
            for sy in sy0..sy1 {
                let row_off = (sy as usize) * (sw as usize) * 4;
                for sx in sx0..sx1 {
                    let off = row_off + (sx as usize) * 4;
                    if off + 4 <= src.len() {
                        b_sum += src[off] as u64;
                        g_sum += src[off + 1] as u64;
                        r_sum += src[off + 2] as u64;
                        a_sum += src[off + 3] as u64;
                        count += 1;
                    }
                }
            }
            let denom = count.max(1);
            let dst_off = ((dy as usize) * (dw as usize) + (dx as usize)) * 4;
            out[dst_off] = (b_sum / denom) as u8;
            out[dst_off + 1] = (g_sum / denom) as u8;
            out[dst_off + 2] = (r_sum / denom) as u8;
            out[dst_off + 3] = (a_sum / denom) as u8;
        }
    }
    out
}

pub fn decode_shell_thumbnail(
    path: &WidePath,
    edge: u32,
    cache_only: bool,
) -> Result<Option<ThumbBitmap>, String> {
    let clean = strip_extended_prefix_string(path);
    let wide: Vec<u16> = clean.encode_utf16().chain(Some(0)).collect();
    let factory: IShellItemImageFactory =
        unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }
            .map_err(|e| format!("Shell item: {e}"))?;
    let mut flags = SIIGBF_THUMBNAILONLY | SIIGBF_RESIZETOFIT;
    if cache_only {
        flags |= SIIGBF_INCACHEONLY;
    }
    let size = SIZE {
        cx: edge as i32,
        cy: edge as i32,
    };
    let hbmp = match unsafe { factory.GetImage(size, flags) } {
        Ok(b) if !b.is_invalid() => OwnedHbitmap(b),
        Ok(_) => return Ok(None),
        Err(e) => {
            if cache_only {
                return Ok(None);
            }
            return Err(format!("Shell thumbnail: {e}"));
        }
    };

    let mut bm = BITMAP::default();
    let obj_res = unsafe {
        GetObjectW(
            HGDIOBJ(hbmp.0.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut _),
        )
    };
    if obj_res == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
        return Ok(None);
    }
    let w = bm.bmWidth as u32;
    let h = bm.bmHeight as u32;
    if w > 4096 || h > 4096 || (w as u64).saturating_mul(h as u64) > 16_000_000 {
        return Ok(None);
    }
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
    let hdc = unsafe { CreateCompatibleDC(None) };
    if hdc.is_invalid() {
        return Err("CreateCompatibleDC failed".to_string());
    }
    let lines = unsafe {
        GetDIBits(
            hdc,
            hbmp.0,
            0,
            h,
            Some(bgra.as_mut_ptr() as *mut _),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    unsafe {
        let _ = DeleteDC(hdc);
    }
    if lines == 0 {
        return Ok(None);
    }
    fix_zero_alpha_bgra(&mut bgra);
    if w > edge || h > edge {
        let (dw, dh) = fit_edge(w, h, edge);
        let scaled = downscale_bgra(&bgra, w, h, dw, dh);
        Ok(Some(ThumbBitmap {
            width: dw,
            height: dh,
            bgra: scaled,
        }))
    } else {
        Ok(Some(ThumbBitmap {
            width: w,
            height: h,
            bgra,
        }))
    }
}

pub fn decode_best_thumbnail(
    factory: Option<&IWICImagingFactory>,
    path: &WidePath,
    edge: u32,
    cloud_or_offline: bool,
) -> Result<Option<ThumbBitmap>, String> {
    if let Ok(Some(bmp)) = decode_shell_thumbnail(path, edge, cloud_or_offline) {
        return Ok(Some(bmp));
    }
    if cloud_or_offline {
        return Ok(None);
    }
    if let Some(wic) = factory {
        return decode_thumbnail_with_factory_edge(wic, path, edge);
    }
    Ok(None)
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
    fn exif_orientation_mapping_covers_all_standard_values() {
        assert_eq!(exif_orientation_to_wic_transform(0), None);
        assert_eq!(exif_orientation_to_wic_transform(1), None);
        assert_eq!(
            exif_orientation_to_wic_transform(2),
            Some(WICBitmapTransformFlipHorizontal)
        );
        assert_eq!(
            exif_orientation_to_wic_transform(3),
            Some(WICBitmapTransformRotate180)
        );
        assert_eq!(
            exif_orientation_to_wic_transform(4),
            Some(WICBitmapTransformFlipVertical)
        );
        assert_eq!(
            exif_orientation_to_wic_transform(5),
            Some(WICBitmapTransformOptions(
                WICBitmapTransformRotate90.0 | WICBitmapTransformFlipHorizontal.0
            ))
        );
        assert_eq!(
            exif_orientation_to_wic_transform(6),
            Some(WICBitmapTransformRotate90)
        );
        assert_eq!(
            exif_orientation_to_wic_transform(7),
            Some(WICBitmapTransformOptions(
                WICBitmapTransformRotate270.0 | WICBitmapTransformFlipHorizontal.0
            ))
        );
        assert_eq!(
            exif_orientation_to_wic_transform(8),
            Some(WICBitmapTransformRotate270)
        );
    }

    #[test]
    fn cloud_and_offline_attributes_are_detected() {
        assert!(!is_cloud_or_offline_attrs(0));
        assert!(!is_cloud_or_offline_attrs(0x20));
        assert!(is_cloud_or_offline_attrs(0x1000));
        assert!(is_cloud_or_offline_attrs(0x0004_0000));
        assert!(is_cloud_or_offline_attrs(0x0040_0000));
    }

    #[test]
    fn shell_candidates_and_pixel_helpers_work() {
        assert!(shell_thumbnail_candidate("mp4", 1024));
        assert!(shell_thumbnail_candidate(".PDF", 1024));
        assert!(shell_thumbnail_candidate("png", 1024));
        assert!(!shell_thumbnail_candidate("txt", 1024));
        assert!(!shell_thumbnail_candidate("mp4", 0));

        let mut zero_alpha = vec![10, 20, 30, 0, 40, 50, 60, 0];
        fix_zero_alpha_bgra(&mut zero_alpha);
        assert_eq!(zero_alpha, vec![10, 20, 30, 255, 40, 50, 60, 255]);

        let mut has_alpha = vec![10, 20, 30, 0, 40, 50, 60, 128];
        fix_zero_alpha_bgra(&mut has_alpha);
        assert_eq!(has_alpha, vec![10, 20, 30, 0, 40, 50, 60, 128]);

        let src = vec![
            10, 20, 30, 255, 30, 40, 50, 255, 50, 60, 70, 255, 70, 80, 90, 255,
        ];
        let scaled = downscale_bgra(&src, 2, 2, 1, 1);
        assert_eq!(scaled, vec![40, 50, 60, 255]);

        let _com = ComGuard::enter();
        let dir = std::env::temp_dir().join(format!("lc-thumb-best-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("pixel.png");
        std::fs::write(&path, TINY_PNG).unwrap();
        let wp = WidePath::from_os_str(path.as_os_str());
        let wic = create_wic_factory().ok();
        let bmp = decode_best_thumbnail(wic.as_ref(), &wp, THUMB_EDGE, false)
            .unwrap()
            .expect("best thumbnail decoded");
        assert!(bmp.width >= 1 && bmp.width <= THUMB_EDGE);
        assert!(bmp.height >= 1 && bmp.height <= THUMB_EDGE);
        let _ = std::fs::remove_dir_all(&dir);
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
