//! Amber semantic tokens and native painting helpers for Broiler's Win32 surfaces.
//!
//! The application remains made of system controls and the existing callbacks. Amber supplies the
//! surface hierarchy, warm text, and one meaningful accent without replacing the Windows interaction
//! model with a custom framework.

use std::ffi::c_void;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::{
    GetStockObject, SetBkColor, SetBkMode, SetDCBrushColor, SetTextColor, HBRUSH, HDC,
    DC_BRUSH, TRANSPARENT,
};
use windows_sys::Win32::UI::Controls::SetWindowTheme;

pub type Color = (u8, u8, u8);

// Selected Paveconel instrument treatment, from its current ui_theme.rs.
pub const WINDOW: Color = (18, 14, 9);
pub const SURFACE: Color = (32, 24, 13);
pub const SURFACE_RAISED: Color = (116, 84, 32);
pub const TEXT: Color = (244, 207, 82);
pub const TEXT_MUTED: Color = (177, 142, 76);
pub const ACCENT: Color = (244, 208, 77);
pub const BORDER: Color = (116, 84, 32);
pub const DANGER: Color = (255, 104, 63);
pub const WARNING: Color = (255, 164, 31);
pub const SUCCESS: Color = (127, 207, 151);

/// Private font registration and cached GDI fonts live as long as the process, not individual HWNDs.
pub unsafe fn body_font(dpi: u32) -> windows_sys::Win32::Graphics::Gdi::HFONT {
    use std::sync::{Mutex, OnceLock};
    use windows_sys::Win32::Graphics::Gdi::*;
    static REGISTRATION: OnceLock<usize> = OnceLock::new();
    static FONTS: OnceLock<Mutex<std::collections::BTreeMap<u32, usize>>> = OnceLock::new();
    const DATA: &[u8] = include_bytes!("../../assets/ShareTechMono-Regular.ttf");
    let registered = *REGISTRATION.get_or_init(|| {
        let mut count = 0;
        AddFontMemResourceEx(DATA.as_ptr().cast(), DATA.len() as u32, std::ptr::null(), &mut count) as usize
    });
    let dpi = dpi.clamp(96, 768);
    let mut fonts = FONTS.get_or_init(|| Mutex::new(std::collections::BTreeMap::new())).lock()
        .unwrap_or_else(|error| error.into_inner());
    *fonts.entry(dpi).or_insert_with(|| {
        let face: Vec<u16> = if registered != 0 { "Share Tech Mono" } else { "Consolas" }
            .encode_utf16().chain(Some(0)).collect();
        CreateFontW(-(((15 * dpi + 48) / 96) as i32), 0, 0, 0, 400, 0, 0, 0,
            DEFAULT_CHARSET as u32, 0, 0, CLEARTYPE_QUALITY as u32, 0, face.as_ptr()) as usize
    }) as HFONT
}

pub unsafe fn apply_font(hwnd: HWND) {
    use windows_sys::Win32::UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::SendMessageW};
    if !hwnd.is_null() {
        SendMessageW(hwnd, 0x0030, body_font(GetDpiForWindow(hwnd)) as usize, 1);
    }
}

pub fn colorref(color: Color) -> u32 {
    color.0 as u32 | ((color.1 as u32) << 8) | ((color.2 as u32) << 16)
}

pub fn contrast_ratio(a: Color, b: Color) -> f32 {
    fn luminance(color: Color) -> f32 {
        fn channel(value: u8) -> f32 {
            let value = value as f32 / 255.0;
            if value <= 0.039_28 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) }
        }
        0.2126 * channel(color.0) + 0.7152 * channel(color.1) + 0.0722 * channel(color.2)
    }
    let (left, right) = (luminance(a), luminance(b));
    let (light, dark) = if left >= right { (left, right) } else { (right, left) };
    (light + 0.05) / (dark + 0.05)
}

/// Disable the control's theme skin so documented CTLCOLOR messages can paint its surface.
/// The control remains a native Win32 control with its standard keyboard and notification contract.
pub unsafe fn apply_native_control(hwnd: HWND) {
    if hwnd.is_null() { return; }
    let empty = [0u16];
    SetWindowTheme(hwnd, empty.as_ptr(), empty.as_ptr());
    super::widgets::install(hwnd);
}

/// Ask the supported Desktop Window Manager attributes for a dark title bar and small corners.
pub unsafe fn apply_window(hwnd: HWND) {
    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(hwnd: HWND, attribute: u32, value: *const c_void, size: u32) -> i32;
    }
    let dark_title: i32 = 1;
    let _ = DwmSetWindowAttribute(hwnd, 20, &dark_title as *const _ as *const c_void, 4);
    let small_corners: u32 = 1; // DWMWCP_DONOTROUND, matching the square reference treatment.
    let _ = DwmSetWindowAttribute(hwnd, 33, &small_corners as *const _ as *const c_void, 4);
    let border_color: u32 = 0xFFFFFFFE; // DWMWA_COLOR_NONE: only our complete client border is visible.
    let _ = DwmSetWindowAttribute(hwnd, 34, &border_color as *const _ as *const c_void, 4);
    let nonclient_policy: u32 = 1; // DWMNCRP_DISABLED: do not clip the custom square frame to native caption corners.
    let _ = DwmSetWindowAttribute(hwnd, 2, &nonclient_policy as *const _ as *const c_void, 4);
    super::chrome::install(hwnd);
}

/// Return the stock DC brush after setting its colour. Stock brushes do not leak per paint message.
pub unsafe fn brush(hdc: HDC, background: Color, text: Color) -> HBRUSH {
    SetBkMode(hdc, TRANSPARENT as i32);
    SetBkColor(hdc, colorref(background));
    SetTextColor(hdc, colorref(text));
    SetDCBrushColor(hdc, colorref(background));
    GetStockObject(DC_BRUSH as i32) as HBRUSH
}

pub unsafe fn surface_brush(hdc: HDC) -> HBRUSH { brush(hdc, SURFACE, TEXT) }
pub unsafe fn muted_brush(hdc: HDC) -> HBRUSH { brush(hdc, SURFACE, TEXT_MUTED) }
pub unsafe fn danger_brush(hdc: HDC) -> HBRUSH { brush(hdc, SURFACE, DANGER) }
pub fn accent_colorref() -> u32 { colorref(ACCENT) }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_matches_the_selected_paveconel_reference() {
        assert_eq!(WINDOW, (18, 14, 9));
        assert_eq!(SURFACE, (32, 24, 13));
        assert_eq!(BORDER, (116, 84, 32));
        assert_eq!(TEXT, (244, 207, 82));
        assert_eq!(TEXT_MUTED, (177, 142, 76));
        assert_eq!(ACCENT, (244, 208, 77));
        assert_eq!(DANGER, (255, 104, 63));
        assert_eq!(WARNING, (255, 164, 31));
    }

    #[test]
    fn amber_palette_has_distinct_surface_roles() {
        assert_ne!(WINDOW, SURFACE);
        assert_ne!(SURFACE, SURFACE_RAISED);
        assert_ne!(TEXT, TEXT_MUTED);
        assert_ne!(ACCENT, BORDER);
    }

    #[test]
    fn amber_text_meets_body_contrast_on_both_surfaces() {
        assert!(contrast_ratio(TEXT, WINDOW) >= 4.5);
        assert!(contrast_ratio(TEXT, SURFACE) >= 4.5);
        assert!(contrast_ratio(TEXT_MUTED, SURFACE) >= 4.5);
    }

    #[test]
    fn amber_state_colors_are_not_the_only_state_cue() {
        assert_ne!(ACCENT, DANGER);
        assert_ne!(ACCENT, WARNING);
        assert_ne!(ACCENT, SUCCESS);
    }
}
