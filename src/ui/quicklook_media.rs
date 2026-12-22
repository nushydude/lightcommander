use crate::crash;
use crate::fs::thumbs::create_wic_factory;
use crate::model::location::WidePath;
use crate::shell::file_ops::strip_extended_prefix_string;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
use windows::Storage::StorageFile;
use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICBmpEncoder, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory, WICConvertBitmapSource,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::Media::MediaFoundation::{
    IMFPMediaPlayer, IMFPMediaPlayerCallback, MFP_CREATION_OPTIONS, MFP_MEDIAPLAYER_STATE,
    MFP_MEDIAPLAYER_STATE_PAUSED, MFP_MEDIAPLAYER_STATE_PLAYING, MFP_OPTION_NONE,
    MFP_POSITIONTYPE_100NS,
};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Variant::{VT_I8, VT_UI8};
use windows::core::{BOOL, HRESULT, HSTRING, Interface, PCSTR, PCWSTR, w};

const PDF_PAGE_CACHE_CAP: usize = 6;
const PDF_PANIC_MESSAGE: &str = "An unexpected error occurred while building the preview.";
/// Requests of this size panic, to test that the thread survives.
#[cfg(test)]
const PANIC_EDGE: u32 = 777;

#[derive(Clone)]
pub struct PdfRenderedPage {
    pub page_index: u32,
    pub page_count: u32,
    pub width: u32,
    pub height: u32,
    pub bgra: Arc<Vec<u8>>,
}

pub struct PdfRenderResult {
    pub generation: u64,
    pub result: Result<PdfRenderedPage, String>,
}

struct PdfWorkerControl {
    shutdown: bool,
    requested: Option<(u64, u32, u32)>,
}

/// Persistent WinRT `PdfDocument` session running on a dedicated MTA thread
/// with fast uncompressed BMP output, bounded LRU cache, and background
/// prefetch of adjacent pages.
pub struct PdfSession {
    ctrl: Arc<(Mutex<PdfWorkerControl>, Condvar)>,
}

impl Drop for PdfSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct MtaComGuard(bool);
impl Drop for MtaComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

impl PdfSession {
    pub fn start(
        path: WidePath,
        initial_gen: u64,
        initial_edge: u32,
        gen_counter: Arc<AtomicU64>,
        on_ready: impl Fn(PdfRenderResult) + Send + 'static,
    ) -> Self {
        let ctrl = Arc::new((
            Mutex::new(PdfWorkerControl {
                shutdown: false,
                requested: Some((initial_gen, 0, initial_edge)),
            }),
            Condvar::new(),
        ));
        let ctrl_worker = Arc::clone(&ctrl);

        let _ = thread::Builder::new()
            .name("lc-quicklook-pdf".into())
            .spawn(move || {
                let _com =
                    MtaComGuard(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok());

                let wic = match create_wic_factory() {
                    Ok(f) => f,
                    Err(e) => {
                        on_ready(PdfRenderResult {
                            generation: initial_gen,
                            result: Err(e),
                        });
                        return;
                    }
                };

                let opened = crash::catch(|| open_pdf_document_mta(&path))
                    .unwrap_or_else(|| Err(PDF_PANIC_MESSAGE.to_string()));
                let (doc, page_count) = match opened {
                    Ok(pair) => pair,
                    Err(e) => {
                        on_ready(PdfRenderResult {
                            generation: initial_gen,
                            result: Err(e),
                        });
                        return;
                    }
                };

                let mut cache: VecDeque<(u32, u32, PdfRenderedPage)> =
                    VecDeque::with_capacity(PDF_PAGE_CACHE_CAP);
                let mut last_served: Option<(u32, u32)> = None;

                loop {
                    let req_or_idle = {
                        let (lock, cv) = &*ctrl_worker;
                        let mut g = lock.lock().unwrap();
                        loop {
                            if g.shutdown {
                                return;
                            }
                            if let Some(req) = g.requested.take() {
                                break Some(req);
                            }
                            if let Some((cur, edge)) = last_served
                                && next_prefetch_candidate(cur, page_count, edge, &cache).is_some()
                            {
                                break None;
                            }
                            g = cv.wait(g).unwrap();
                        }
                    };

                    if let Some((req_gen, raw_idx, max_edge)) = req_or_idle {
                        if req_gen != gen_counter.load(Ordering::Acquire) {
                            continue;
                        }
                        let idx = raw_idx.min(page_count - 1);
                        let result = if let Some(cached) = cache_get(&mut cache, idx, max_edge) {
                            Ok(cached)
                        } else {
                            let res = crash::catch(|| {
                                #[cfg(test)]
                                assert!(max_edge != PANIC_EDGE, "test panic in the PDF thread");
                                render_page_with_doc(&doc, &wic, idx, page_count, max_edge)
                            })
                            .unwrap_or_else(|| Err(PDF_PANIC_MESSAGE.to_string()));
                            if let Ok(ref page) = res {
                                cache_insert(&mut cache, idx, max_edge, page.clone());
                            }
                            res
                        };
                        last_served = Some((idx, max_edge));
                        if req_gen == gen_counter.load(Ordering::Acquire) {
                            on_ready(PdfRenderResult {
                                generation: req_gen,
                                result,
                            });
                        }
                    } else if let Some((cur, max_edge)) = last_served
                        && let Some(pf_idx) =
                            next_prefetch_candidate(cur, page_count, max_edge, &cache)
                    {
                        let page = crash::catch(|| {
                            render_page_with_doc(&doc, &wic, pf_idx, page_count, max_edge)
                        });
                        if let Some(Ok(page)) = page {
                            cache_insert(&mut cache, pf_idx, max_edge, page);
                        } else {
                            // Trying the same page again at once would never end.
                            last_served = None;
                        }
                    }
                }
            });

        Self { ctrl }
    }

    pub fn request_page(&self, generation: u64, page_index: u32, max_edge: u32) {
        let (lock, cv) = &*self.ctrl;
        if let Ok(mut g) = lock.lock() {
            g.requested = Some((generation, page_index, max_edge));
            cv.notify_one();
        }
    }

    pub fn shutdown(&self) {
        let (lock, cv) = &*self.ctrl;
        if let Ok(mut g) = lock.lock() {
            g.shutdown = true;
            g.requested = None;
            cv.notify_all();
        }
    }
}

fn cache_get(
    cache: &mut VecDeque<(u32, u32, PdfRenderedPage)>,
    page_index: u32,
    max_edge: u32,
) -> Option<PdfRenderedPage> {
    let pos = cache
        .iter()
        .position(|(idx, edge, _)| *idx == page_index && *edge == max_edge)?;
    let entry = cache.remove(pos)?;
    let page = entry.2.clone();
    cache.push_back(entry);
    Some(page)
}

fn cache_insert(
    cache: &mut VecDeque<(u32, u32, PdfRenderedPage)>,
    page_index: u32,
    max_edge: u32,
    page: PdfRenderedPage,
) {
    if let Some(pos) = cache
        .iter()
        .position(|(idx, edge, _)| *idx == page_index && *edge == max_edge)
    {
        cache.remove(pos);
    } else if cache.len() >= PDF_PAGE_CACHE_CAP {
        cache.pop_front();
    }
    cache.push_back((page_index, max_edge, page));
}

fn next_prefetch_candidate(
    cur: u32,
    page_count: u32,
    max_edge: u32,
    cache: &VecDeque<(u32, u32, PdfRenderedPage)>,
) -> Option<u32> {
    if page_count <= 1 {
        return None;
    }
    let candidates = [cur.checked_add(1), cur.checked_sub(1), cur.checked_add(2)];
    candidates.into_iter().flatten().find(|&cand| {
        cand < page_count
            && !cache
                .iter()
                .any(|(idx, edge, _)| *idx == cand && *edge == max_edge)
    })
}

fn open_pdf_document_mta(path: &WidePath) -> Result<(PdfDocument, u32), String> {
    let clean = strip_extended_prefix_string(path);
    let hpath = HSTRING::from(clean.as_str());
    let file = StorageFile::GetFileFromPathAsync(&hpath)
        .map_err(|e| format!("Failed to open PDF path: {e}"))?
        .join()
        .map_err(|e| format!("Failed to access PDF file: {e}"))?;

    let doc = PdfDocument::LoadFromFileAsync(&file)
        .map_err(|e| format!("Failed to load PDF: {e}"))?
        .join()
        .map_err(|e| {
            let code = e.code().0 as u32;
            if code == 0x8007_0056 || code == 0x8007_0005 {
                "Password-protected PDF — open to view.".to_string()
            } else {
                format!("Unable to render PDF ({})", e.message())
            }
        })?;

    let page_count = doc
        .PageCount()
        .map_err(|e| format!("Failed to read PDF page count: {e}"))?;
    if page_count == 0 {
        return Err("PDF document has no pages.".to_string());
    }
    Ok((doc, page_count))
}

fn render_page_with_doc(
    doc: &PdfDocument,
    wic: &IWICImagingFactory,
    idx: u32,
    page_count: u32,
    max_edge: u32,
) -> Result<PdfRenderedPage, String> {
    let page = doc
        .GetPage(idx)
        .map_err(|e| format!("Failed to load PDF page: {e}"))?;
    let sz = page
        .Size()
        .map_err(|e| format!("Failed to read PDF page size: {e}"))?;

    let edge_cap = max_edge.max(256) as f32;
    let pw = sz.Width.max(1.0);
    let ph = sz.Height.max(1.0);
    let scale = (edge_cap / pw).min(edge_cap / ph);
    let dw = (pw * scale).round().clamp(1.0, edge_cap) as u32;
    let dh = (ph * scale).round().clamp(1.0, edge_cap) as u32;

    let opts = PdfPageRenderOptions::new()
        .map_err(|e| format!("Failed to create PDF render options: {e}"))?;
    let _ = opts.SetDestinationWidth(dw);
    let _ = opts.SetDestinationHeight(dh);
    // Uncompressed BMP skips PNG zlib compression inside Windows.Data.Pdf.
    let _ = opts.SetBitmapEncoderId(CLSID_WICBmpEncoder);

    let stream = InMemoryRandomAccessStream::new()
        .map_err(|e| format!("Failed to allocate PDF stream: {e}"))?;
    if page
        .RenderWithOptionsToStreamAsync(&stream, &opts)
        .map_err(|e| format!("Failed to render PDF page: {e}"))?
        .join()
        .is_err()
    {
        let fallback_opts = PdfPageRenderOptions::new()
            .map_err(|e| format!("Failed to create PDF render options: {e}"))?;
        let _ = fallback_opts.SetDestinationWidth(dw);
        let _ = fallback_opts.SetDestinationHeight(dh);
        let _ = stream.Seek(0);
        page.RenderWithOptionsToStreamAsync(&stream, &fallback_opts)
            .map_err(|e| format!("Failed to render PDF page: {e}"))?
            .join()
            .map_err(|e| format!("PDF page render failed: {e}"))?;
    }

    let size_u64 = stream
        .Size()
        .map_err(|e| format!("Failed to read rendered stream size: {e}"))?;
    let size = u32::try_from(size_u64).map_err(|_| "Rendered PDF image too large".to_string())?;
    if size == 0 {
        return Err("Rendered PDF page is empty.".to_string());
    }

    let input = stream
        .GetInputStreamAt(0)
        .map_err(|e| format!("Failed to read PDF stream: {e}"))?;
    let reader = DataReader::CreateDataReader(&input)
        .map_err(|e| format!("Failed to create PDF DataReader: {e}"))?;
    reader
        .LoadAsync(size)
        .map_err(|e| format!("Failed to load rendered PDF bytes: {e}"))?
        .join()
        .map_err(|e| format!("Failed to read rendered PDF bytes: {e}"))?;
    let mut encoded = vec![0u8; size as usize];
    reader
        .ReadBytes(&mut encoded)
        .map_err(|e| format!("Failed to copy rendered PDF bytes: {e}"))?;

    let (width, height, bgra) = decode_encoded_image_to_bgra(wic, &encoded)?;
    Ok(PdfRenderedPage {
        page_index: idx,
        page_count,
        width,
        height,
        bgra: Arc::new(bgra),
    })
}

fn decode_encoded_image_to_bgra(
    factory: &IWICImagingFactory,
    encoded: &[u8],
) -> Result<(u32, u32, Vec<u8>), String> {
    let wic_stream = unsafe {
        factory
            .CreateStream()
            .map_err(|e| format!("WIC stream: {e}"))?
    };
    unsafe {
        wic_stream
            .InitializeFromMemory(encoded)
            .map_err(|e| format!("WIC stream init: {e}"))?;
    }
    let decoder = unsafe {
        factory
            .CreateDecoderFromStream(
                &wic_stream,
                std::ptr::null(),
                WICDecodeMetadataCacheOnDemand,
            )
            .map_err(|e| format!("WIC decoder: {e}"))?
    };
    let frame = unsafe { decoder.GetFrame(0).map_err(|e| format!("WIC frame: {e}"))? };
    let converted = unsafe {
        WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, &frame)
            .map_err(|e| format!("WIC convert BGRA: {e}"))?
    };
    let mut w = 0u32;
    let mut h = 0u32;
    unsafe {
        converted
            .GetSize(&mut w, &mut h)
            .map_err(|e| format!("WIC get size: {e}"))?;
    }
    if w == 0 || h == 0 {
        return Err("Empty rendered PDF bitmap".to_string());
    }
    let stride = w.checked_mul(4).ok_or("Bitmap stride overflow")?;
    let total = (stride as usize)
        .checked_mul(h as usize)
        .ok_or("Bitmap size overflow")?;
    let mut bgra = vec![0u8; total];
    unsafe {
        converted
            .CopyPixels(std::ptr::null(), stride, &mut bgra)
            .map_err(|e| format!("WIC copy pixels: {e}"))?;
    }
    Ok((w, h, bgra))
}

type MfpCreateMediaPlayerFn = unsafe extern "system" fn(
    pwszurl: PCWSTR,
    fstartplayback: BOOL,
    creationoptions: MFP_CREATION_OPTIONS,
    pcallback: *mut core::ffi::c_void,
    hwnd: HWND,
    ppmediaplayer: *mut *mut core::ffi::c_void,
) -> HRESULT;

static MFPLAY_ENTRY: OnceLock<Option<MfpCreateMediaPlayerFn>> = OnceLock::new();

fn resolve_mfp_create() -> Option<MfpCreateMediaPlayerFn> {
    *MFPLAY_ENTRY.get_or_init(|| unsafe {
        let Ok(hmod) = LoadLibraryW(w!("mfplay.dll")) else {
            return None;
        };
        let proc = GetProcAddress(hmod, PCSTR(c"MFPCreateMediaPlayer".as_ptr().cast()))?;
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            MfpCreateMediaPlayerFn,
        >(proc))
    })
}

pub struct VideoPlayer {
    player: IMFPMediaPlayer,
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl VideoPlayer {
    pub fn open(host_hwnd: HWND, path: &WidePath) -> Result<Self, String> {
        let Some(create_fn) = resolve_mfp_create() else {
            return Err("Windows Media Foundation (mfplay.dll) unavailable.".to_string());
        };
        let clean = strip_extended_prefix_string(path);
        let wide: Vec<u16> = clean.encode_utf16().chain(Some(0)).collect();
        let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
        let _keep_type = core::marker::PhantomData::<IMFPMediaPlayerCallback>;
        let hr = unsafe {
            create_fn(
                PCWSTR(wide.as_ptr()),
                BOOL(1),
                MFP_OPTION_NONE,
                std::ptr::null_mut(),
                host_hwnd,
                &mut raw,
            )
        };
        if hr.is_err() || raw.is_null() {
            return Err(format!("Unable to play video (0x{:08X}).", hr.0 as u32));
        }
        let player = unsafe { IMFPMediaPlayer::from_raw(raw) };
        Ok(Self { player })
    }

    pub fn state(&self) -> Option<MFP_MEDIAPLAYER_STATE> {
        unsafe { self.player.GetState().ok() }
    }

    pub fn play(&self) {
        unsafe {
            let _ = self.player.Play();
        }
    }

    pub fn pause(&self) {
        unsafe {
            let _ = self.player.Pause();
        }
    }

    pub fn toggle_play_pause(&self) -> bool {
        match self.state() {
            Some(s) if s == MFP_MEDIAPLAYER_STATE_PLAYING => {
                self.pause();
                false
            }
            Some(s) if s == MFP_MEDIAPLAYER_STATE_PAUSED => {
                self.play();
                true
            }
            _ => {
                let mut pv = PROPVARIANT::default();
                unsafe {
                    let inner = &mut *pv.Anonymous.Anonymous;
                    inner.vt = VT_I8;
                    inner.Anonymous.hVal = 0;
                    let _ = self.player.SetPosition(&MFP_POSITIONTYPE_100NS, &pv);
                    let _ = PropVariantClear(&mut pv);
                }
                self.play();
                true
            }
        }
    }

    pub fn is_muted(&self) -> bool {
        unsafe { self.player.GetMute().is_ok_and(|b| b.as_bool()) }
    }

    pub fn toggle_mute(&self) -> bool {
        let next = !self.is_muted();
        unsafe {
            let _ = self.player.SetMute(next);
        }
        next
    }

    pub fn duration_100ns(&self) -> Option<i64> {
        let mut pv = unsafe { self.player.GetDuration(&MFP_POSITIONTYPE_100NS).ok()? };
        read_and_clear_propvariant_i64(&mut pv)
    }

    pub fn position_100ns(&self) -> Option<i64> {
        let mut pv = unsafe { self.player.GetPosition(&MFP_POSITIONTYPE_100NS).ok()? };
        read_and_clear_propvariant_i64(&mut pv)
    }

    pub fn seek_100ns(&self, pos_100ns: i64) {
        let mut pv = PROPVARIANT::default();
        unsafe {
            let inner = &mut *pv.Anonymous.Anonymous;
            inner.vt = VT_I8;
            inner.Anonymous.hVal = pos_100ns.max(0);
            let _ = self.player.SetPosition(&MFP_POSITIONTYPE_100NS, &pv);
            let _ = PropVariantClear(&mut pv);
        }
    }

    pub fn update_video(&self) {
        unsafe {
            let _ = self.player.UpdateVideo();
        }
    }

    pub fn shutdown(&self) {
        unsafe {
            let _ = self.player.Shutdown();
        }
    }
}

fn read_and_clear_propvariant_i64(pv: &mut PROPVARIANT) -> Option<i64> {
    let val = unsafe {
        let inner = &*pv.Anonymous.Anonymous;
        match inner.vt {
            VT_I8 => Some(inner.Anonymous.hVal),
            VT_UI8 => i64::try_from(inner.Anonymous.uhVal).ok(),
            _ => None,
        }
    };
    unsafe {
        let _ = PropVariantClear(pv);
    }
    val
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn build_minimal_two_page_pdf() -> Vec<u8> {
        let mut buf = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![0usize];
        let objects = [
            "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
            "2 0 obj\n<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>\nendobj\n",
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 260] >>\nendobj\n",
            "4 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 260] >>\nendobj\n",
        ];
        for obj in objects {
            offsets.push(buf.len());
            buf.extend_from_slice(obj.as_bytes());
        }
        let xref_pos = buf.len();
        buf.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for off in &offsets[1..] {
            buf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        buf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        buf
    }

    #[test]
    fn pdf_session_renders_bmp_caches_and_prefetches_pages() {
        let pdf_path = std::env::temp_dir().join(format!(
            "lc-ql-pdf-test-{}-{}.pdf",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        std::fs::write(&pdf_path, build_minimal_two_page_pdf()).expect("write temp pdf");
        let wp = WidePath::from_os_str(pdf_path.as_os_str());
        let gen_counter = Arc::new(AtomicU64::new(1));
        let (tx, rx) = mpsc::channel::<PdfRenderResult>();

        let session = PdfSession::start(wp, 1, 900, Arc::clone(&gen_counter), move |res| {
            let _ = tx.send(res);
        });

        let r0 = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("page 0 timed out");
        assert_eq!(r0.generation, 1);
        let p0 = r0.result.expect("page 0 render");
        assert_eq!(p0.page_index, 0);
        assert_eq!(p0.page_count, 2);
        assert!(p0.width > 0 && p0.height > 0);
        assert_eq!(p0.bgra.len(), (p0.width * p0.height * 4) as usize);

        // Wait briefly so background prefetch can warm page 1, then request page 1.
        std::thread::sleep(Duration::from_millis(80));
        gen_counter.store(2, Ordering::Release);
        session.request_page(2, 1, 900);
        let r1 = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("page 1 timed out");
        assert_eq!(r1.generation, 2);
        let p1 = r1.result.expect("page 1 render");
        assert_eq!(p1.page_index, 1);
        assert_eq!(p1.page_count, 2);
        assert_eq!(p1.bgra.len(), (p1.width * p1.height * 4) as usize);

        // A panic on one page is an error for that page only.
        for (generation, edge) in [(3, PANIC_EDGE), (4, 640)] {
            gen_counter.store(generation, Ordering::Release);
            session.request_page(generation, 0, edge);
            let res = rx
                .recv_timeout(Duration::from_secs(10))
                .expect("no answer after a panic");
            assert_eq!(res.generation, generation);
            assert_eq!(res.result.is_err(), edge == PANIC_EDGE);
        }

        session.shutdown();
        let _ = std::fs::remove_file(&pdf_path);
    }
}
