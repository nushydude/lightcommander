use crate::ui::dpi::scale_dip;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, COLOR_3DFACE, COLOR_BTNFACE, COLOR_BTNTEXT, COLOR_GRAYTEXT, COLOR_HIGHLIGHT,
    COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT, CreateFontW, CreatePen, CreateSolidBrush,
    DeleteObject, FONT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, GetSysColor, HBRUSH,
    HFONT, HGDIOBJ, HPEN, PS_SOLID,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_READ, REG_DWORD, REG_VALUE_TYPE, RRF_RT_REG_DWORD, RegCloseKey,
    RegGetValueW, RegOpenKeyExW,
};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, HICON, IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED, LoadImageW, SM_CXICON,
    SM_CXSMICON, SPI_GETHIGHCONTRAST, SystemParametersInfoW,
};
use windows::core::PCWSTR;

#[inline]
pub const fn rgb_ref(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeKind {
    Light,
    Dark,
    HighContrast,
}

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub kind: ThemeKind,
    pub page: COLORREF,
    pub bar: COLORREF,
    pub tree_bg: COLORREF,
    pub input_bg: COLORREF,
    pub text: COLORREF,
    pub secondary: COLORREF,
    pub disabled: COLORREF,
    pub focus: COLORREF,
    pub selection: COLORREF,
    pub selection_text: COLORREF,
    pub inactive_selection: COLORREF,
    pub divider: COLORREF,
    pub folder_top: COLORREF,
    pub update_bg: COLORREF,
    pub update_hover: COLORREF,
    pub update_border: COLORREF,
    pub menu_bg: COLORREF,
    pub danger: COLORREF,
    pub danger_hover: COLORREF,
    pub warm_accent: COLORREF,
}

impl Palette {
    pub fn light() -> Self {
        Self {
            kind: ThemeKind::Light,
            page: rgb_ref(0xFA, 0xF9, 0xF5),
            bar: rgb_ref(0xF2, 0xF1, 0xEB),
            tree_bg: rgb_ref(0xF6, 0xF5, 0xEF),
            input_bg: rgb_ref(0xFF, 0xFF, 0xFD),
            text: rgb_ref(0x2B, 0x31, 0x2C),
            secondary: rgb_ref(0x60, 0x67, 0x5F),
            disabled: rgb_ref(0xAC, 0xB0, 0xA9),
            focus: rgb_ref(0x3A, 0x61, 0x4A),
            selection: rgb_ref(0xE4, 0xEE, 0xE2),
            selection_text: rgb_ref(0x2B, 0x31, 0x2C),
            inactive_selection: rgb_ref(0xEA, 0xED, 0xE6),
            divider: rgb_ref(0xDC, 0xDD, 0xD4),
            folder_top: rgb_ref(0xDD, 0xA1, 0x42),
            update_bg: rgb_ref(221, 236, 224),
            update_hover: rgb_ref(206, 226, 210),
            update_border: rgb_ref(174, 202, 181),
            menu_bg: rgb_ref(0xFF, 0xFF, 0xFD),
            danger: rgb_ref(0xB8, 0x3B, 0x3B),
            danger_hover: rgb_ref(0xF6, 0xE6, 0xE5),
            warm_accent: rgb_ref(0xB8, 0x7D, 0x20),
        }
    }

    pub fn dark() -> Self {
        Self {
            kind: ThemeKind::Dark,
            page: rgb_ref(0x1A, 0x1D, 0x1B),
            bar: rgb_ref(0x22, 0x26, 0x23),
            tree_bg: rgb_ref(0x1D, 0x21, 0x1F),
            input_bg: rgb_ref(0x22, 0x26, 0x23),
            text: rgb_ref(0xE4, 0xE8, 0xE2),
            secondary: rgb_ref(0xA9, 0xB3, 0xAA),
            disabled: rgb_ref(0x72, 0x7C, 0x75),
            focus: rgb_ref(0x76, 0xC0, 0x90),
            selection: rgb_ref(0x26, 0x3C, 0x2E),
            selection_text: rgb_ref(0xE4, 0xE8, 0xE2),
            inactive_selection: rgb_ref(0x26, 0x2C, 0x28),
            divider: rgb_ref(0x3F, 0x46, 0x41),
            folder_top: rgb_ref(0xDD, 0xA1, 0x42),
            update_bg: rgb_ref(36, 60, 45),
            update_hover: rgb_ref(46, 74, 56),
            update_border: rgb_ref(64, 108, 78),
            menu_bg: rgb_ref(0x23, 0x27, 0x24),
            danger: rgb_ref(0xE8, 0x7A, 0x7A),
            danger_hover: rgb_ref(0x3B, 0x24, 0x25),
            warm_accent: rgb_ref(0xE5, 0xAF, 0x52),
        }
    }

    pub fn high_contrast() -> Self {
        unsafe {
            let win = COLORREF(GetSysColor(COLOR_WINDOW));
            let win_text = COLORREF(GetSysColor(COLOR_WINDOWTEXT));
            let btn_face = COLORREF(GetSysColor(COLOR_BTNFACE));
            let btn_text = COLORREF(GetSysColor(COLOR_BTNTEXT));
            let hi = COLORREF(GetSysColor(COLOR_HIGHLIGHT));
            let hi_text = COLORREF(GetSysColor(COLOR_HIGHLIGHTTEXT));
            let gray = COLORREF(GetSysColor(COLOR_GRAYTEXT));
            let face3d = COLORREF(GetSysColor(COLOR_3DFACE));
            Self {
                kind: ThemeKind::HighContrast,
                page: win,
                bar: btn_face,
                tree_bg: win,
                input_bg: win,
                text: win_text,
                secondary: btn_text,
                disabled: gray,
                focus: hi,
                selection: hi,
                selection_text: hi_text,
                inactive_selection: face3d,
                divider: gray,
                folder_top: hi,
                update_bg: hi,
                update_hover: hi,
                update_border: btn_text,
                menu_bg: win,
                danger: win_text,
                danger_hover: hi,
                warm_accent: hi,
            }
        }
    }

    pub fn detect() -> Self {
        if is_high_contrast() {
            Self::high_contrast()
        } else if is_system_dark_mode() {
            Self::dark()
        } else {
            Self::light()
        }
    }
}

pub fn is_high_contrast() -> bool {
    let mut hc = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            hc.cbSize,
            Some(&mut hc as *mut _ as *mut _),
            Default::default(),
        )
    };
    ok.is_ok() && (hc.dwFlags & HCF_HIGHCONTRASTON) != Default::default()
}

pub fn is_system_dark_mode() -> bool {
    read_hkcu_dword(
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        "AppsUseLightTheme",
    )
    .is_some_and(|v| v == 0)
}

pub fn read_text_scale_factor() -> u32 {
    read_hkcu_dword(r"Software\Microsoft\Accessibility", "TextScaleFactor")
        .map(|v| v.clamp(100, 225))
        .unwrap_or(100)
}

fn read_hkcu_dword(subkey: &str, value_name: &str) -> Option<u32> {
    let sub_w: Vec<u16> = subkey.encode_utf16().chain(Some(0)).collect();
    let val_w: Vec<u16> = value_name.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let mut hkey = Default::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sub_w.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return None;
        }
        let mut data: u32 = 0;
        let mut size: u32 = std::mem::size_of::<u32>() as u32;
        let mut kind = REG_VALUE_TYPE(REG_DWORD.0);
        let res = RegGetValueW(
            hkey,
            None,
            PCWSTR(val_w.as_ptr()),
            RRF_RT_REG_DWORD,
            Some(&mut kind),
            Some(&mut data as *mut _ as *mut _),
            Some(&mut size),
        );
        let _ = RegCloseKey(hkey);
        if res.is_ok() { Some(data) } else { None }
    }
}

pub fn apply_immersive_dark_titlebar(hwnd: HWND, palette: &Palette) {
    let dark: i32 = i32::from(palette.kind == ThemeKind::Dark);
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        let caption = palette.bar.0;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            &caption as *const _ as *const _,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

pub fn apply_control_theme(ctrl: HWND, dark: bool) {
    windows::core::link!("uxtheme.dll" "system" fn SetWindowTheme(
        hwnd: HWND,
        pszsubappname: PCWSTR,
        pszsubidlist: PCWSTR,
    ) -> windows::core::HRESULT);
    let sub: Vec<u16> = if dark {
        "DarkMode_Explorer\0".encode_utf16().collect()
    } else {
        "Explorer\0".encode_utf16().collect()
    };
    unsafe {
        let _ = SetWindowTheme(ctrl, PCWSTR(sub.as_ptr()), PCWSTR::null());
    }
}

pub fn load_app_icon(small: bool) -> HICON {
    let metric = if small { SM_CXSMICON } else { SM_CXICON };
    let size = unsafe { GetSystemMetrics(metric) }.max(if small { 16 } else { 32 });
    let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
    unsafe {
        LoadImageW(
            Some(hinst),
            PCWSTR(std::ptr::without_provenance::<u16>(1)),
            IMAGE_ICON,
            size,
            size,
            LR_DEFAULTCOLOR | LR_SHARED,
        )
        .map(|h| HICON(h.0))
        .unwrap_or_default()
    }
}

pub struct ThemeResources {
    pub palette: Palette,
    pub brush_page: HBRUSH,
    pub brush_bar: HBRUSH,
    pub brush_tree: HBRUSH,
    pub brush_input: HBRUSH,
    pub brush_sel: HBRUSH,
    pub brush_focus: HBRUSH,
    pub brush_divider: HBRUSH,
    pub brush_update_bg: HBRUSH,
    pub brush_update_hover: HBRUSH,
    pub pen_update_border: HPEN,
    pub pen_divider: HPEN,
    pub pen_focus: HPEN,
    pub font_body: HFONT,
    pub font_semibold: HFONT,
    pub font_secondary: HFONT,
    pub font_title: HFONT,
    pub font_icon: HFONT,
    pub font_icon_sm: HFONT,
}

impl ThemeResources {
    pub fn new(palette: Palette, dpi: u32) -> Self {
        let text_scale = read_text_scale_factor();
        let scaled_font = |dip: i32| -> i32 {
            let px = scale_dip(dip, dpi);
            -((px * text_scale as i32 + 50) / 100)
        };
        unsafe {
            let brush_page = CreateSolidBrush(palette.page);
            let brush_bar = CreateSolidBrush(palette.bar);
            let brush_tree = CreateSolidBrush(palette.tree_bg);
            let brush_input = CreateSolidBrush(palette.input_bg);
            let brush_sel = CreateSolidBrush(palette.selection);
            let brush_focus = CreateSolidBrush(palette.focus);
            let brush_divider = CreateSolidBrush(palette.divider);
            let brush_update_bg = CreateSolidBrush(palette.update_bg);
            let brush_update_hover = CreateSolidBrush(palette.update_hover);
            let pen_update_border = CreatePen(PS_SOLID, 1, palette.update_border);
            let pen_divider = CreatePen(PS_SOLID, 1, palette.divider);
            let pen_focus = CreatePen(PS_SOLID, 1, palette.focus);

            let font_body = make_font("Segoe UI", scaled_font(14), 400);
            let font_semibold = make_font("Segoe UI", scaled_font(14), 600);
            let font_secondary = make_font("Segoe UI", scaled_font(13), 400);
            let font_title = make_font("Segoe UI", scaled_font(16), 600);
            let font_icon = make_font("Segoe Fluent Icons", -scale_dip(16, dpi), 400);
            let font_icon_sm = make_font("Segoe Fluent Icons", -scale_dip(11, dpi), 400);

            Self {
                palette,
                brush_page,
                brush_bar,
                brush_tree,
                brush_input,
                brush_sel,
                brush_focus,
                brush_divider,
                brush_update_bg,
                brush_update_hover,
                pen_update_border,
                pen_divider,
                pen_focus,
                font_body,
                font_semibold,
                font_secondary,
                font_title,
                font_icon,
                font_icon_sm,
            }
        }
    }
}

impl Drop for ThemeResources {
    fn drop(&mut self) {
        unsafe {
            for obj in [
                HGDIOBJ(self.brush_page.0),
                HGDIOBJ(self.brush_bar.0),
                HGDIOBJ(self.brush_tree.0),
                HGDIOBJ(self.brush_input.0),
                HGDIOBJ(self.brush_sel.0),
                HGDIOBJ(self.brush_focus.0),
                HGDIOBJ(self.brush_divider.0),
                HGDIOBJ(self.brush_update_bg.0),
                HGDIOBJ(self.brush_update_hover.0),
                HGDIOBJ(self.pen_update_border.0),
                HGDIOBJ(self.pen_divider.0),
                HGDIOBJ(self.pen_focus.0),
                HGDIOBJ(self.font_body.0),
                HGDIOBJ(self.font_semibold.0),
                HGDIOBJ(self.font_secondary.0),
                HGDIOBJ(self.font_title.0),
                HGDIOBJ(self.font_icon.0),
                HGDIOBJ(self.font_icon_sm.0),
            ] {
                if !obj.0.is_null() {
                    let _ = DeleteObject(obj);
                }
            }
        }
    }
}

pub(crate) unsafe fn make_font(face: &str, height: i32, weight: i32) -> HFONT {
    let face_w: Vec<u16> = face.encode_utf16().chain(Some(0)).collect();
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            FONT_CHARSET(1), // DEFAULT_CHARSET
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            CLEARTYPE_QUALITY,
            0,
            PCWSTR(face_w.as_ptr()),
        )
    }
}
