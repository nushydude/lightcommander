use windows::Win32::Foundation::HWND;
use windows::Win32::UI::HiDpi::GetDpiForWindow;

pub const BASE_DPI: i32 = 96;

#[derive(Clone, Copy, Debug)]
pub struct DpiMetrics {
    pub dpi: u32,
    pub tab_bar_h: i32,
    pub nav_bar_h: i32,
    pub cmd_bar_h: i32,
    pub status_bar_h: i32,
    pub row_h: i32,
    pub splitter_w: i32,
    pub min_tree_w: i32,
    pub btn_h: i32,
}

impl DpiMetrics {
    pub fn for_hwnd(hwnd: HWND, compact: bool, touch: bool) -> Self {
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let dpi = if dpi == 0 { 96 } else { dpi };
        Self::from_dpi(dpi, compact, touch)
    }

    pub fn from_dpi(dpi: u32, compact: bool, touch: bool) -> Self {
        let s = |dip: i32| scale_dip(dip, dpi);
        let row_dip = if touch {
            44
        } else if compact {
            24
        } else {
            32
        };
        let btn_dip = if touch { 44 } else { 32 };
        Self {
            dpi,
            tab_bar_h: s(40),
            nav_bar_h: s(46),
            cmd_bar_h: s(43),
            status_bar_h: s(28),
            row_h: s(row_dip),
            splitter_w: s(5).max(4),
            min_tree_w: s(150),
            btn_h: s(btn_dip),
        }
    }

    pub fn scale(&self, dip: i32) -> i32 {
        scale_dip(dip, self.dpi)
    }

    pub fn dip_width(&self, client_px_w: i32) -> i32 {
        (client_px_w * BASE_DPI) / (self.dpi as i32).max(1)
    }
}

#[inline]
pub fn scale_dip(dip: i32, dpi: u32) -> i32 {
    ((dip as i64 * dpi as i64 + (BASE_DPI as i64 / 2)) / BASE_DPI as i64) as i32
}
