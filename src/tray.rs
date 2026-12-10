//! The notification-area icons.
//!
//! One icon per controlled monitor, with a stable identity GUID derived from the monitor id, so a
//! restarted coordinator or a restarted Explorer gets the same icon back instead of a duplicate. The
//! shell integration follows the documented contract:
//!
//! * `cbSize` is the size of the SDK's `NOTIFYICONDATAW`. The smaller version-2 and version-3 values
//!   are documented only for running against an older `Shell32.dll`, not for this one.
//! * `NIM_SETVERSION` is called immediately after every `NIM_ADD`, as documented, and identifies the
//!   icon with the same member the addition used. This build adds icons with `NIF_GUID`, so the
//!   version call sets `NIF_GUID` and the same `guidItem`: the shell looks an icon up "either through
//!   its uID or guidItem member", and an identifier that does not match the addition cannot be found.
//! * The version is negotiated per icon, not once per process, and the decoder routes both documented
//!   callback encodings according to the negotiation of the icon the message belongs to.
//! * A refused `NIM_SETVERSION` means "this version is not supported" and nothing more; the API does
//!   not promise `GetLastError`, so no error code is reported as an OS fact.
//!
//! The icons are drawn here rather than loaded from a vendor asset: a coloured glyph with an opaque
//! numeric badge in the bottom-right corner. Icon geometry, the badge and the tooltip text are pure
//! functions, so they are tested without a shell.

use std::ffi::c_void;

use sha2::{Digest, Sha256};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconGetRect, Shell_NotifyIconW, NIF_GUID, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP,
    NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICONDATAW, NOTIFYICONIDENTIFIER,
    NOTIFYICON_VERSION_4,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, GetSystemMetrics,
    IsDialogMessageW, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassExW,
    RegisterWindowMessageW, SetForegroundWindow, SetWindowLongPtrW, TrackPopupMenu, TranslateMessage,
    CREATESTRUCTW,
    GWLP_USERDATA, ICONINFO, MF_STRING, SM_CXSMICON, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    WM_APP, WM_CONTEXTMENU, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSEXW,
    WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::win::wide::to_wide;

/// The private callback message the shell uses for every icon of this window.
const CALLBACK_MESSAGE: u32 = WM_APP + 1;
/// `NIN_SELECT` and `NIN_KEYSELECT` as the shell sends them under version 4.
const NIN_SELECT: u32 = 0x0400;
const NIN_KEYSELECT: u32 = 0x0401;

const MENU_SETTINGS: usize = 1;
const MENU_EXIT: usize = 2;

/// The two commands of the right-click menu, in the order they appear.
///
/// A single ordered list, because building the menu out of ad-hoc `AppendMenuW`/`InsertMenuW` calls is
/// how a separator once landed above both items: `InsertMenuW(menu, MENU_SETTINGS, MF_SEPARATOR, ...)`
/// inserted at position 1 while only one item existed.
pub fn menu_items() -> [(usize, &'static str); 2] {
    [(MENU_SETTINGS, "Settings"), (MENU_EXIT, "Exit")]
}

/// Tray to itself: show the settings window for the current state.
pub const SETTINGS_OPEN: u32 = WM_APP + 42;

/// Tray to itself: re-read the state and update the open settings window.
pub const SETTINGS_REFRESH: u32 = WM_APP + 43;

/// Tray to itself: the coordinator published a state change. Every surface reads the same state.
pub const STATE_CHANGED: u32 = WM_APP + 44;
pub const OPERATION_RESULT: u32 = WM_APP + 45;

const ICON_CLASS: &str = "BroilerTrayHost";
const PUBLICATION_RETRY: usize = 0xB401;
const ICON_RETRY: usize = 0xB402;
const MAX_ADD_ATTEMPTS: u8 = 10;

/// How the user activated an icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activation {
    /// A left click or an Enter key on the focused icon.
    Primary,
    /// Reserved for explicit secondary actions; raw DBLCLK is not a separate activation.
    Secondary,
}

/// The icon artwork a profile can ask for. Names follow the documented set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyph {
    Monitor,
    Custom,
    Day,
    Night,
    Dawn,
    Dusk,
    Coding,
    Reading,
    Movie,
    Gaming,
    Work,
    Presentation,
    Photo,
    Eco,
    Focus,
}

impl Glyph {
    /// The glyph for a profile's icon name, falling back to the neutral monitor.
    pub fn from_name(name: &str) -> Glyph {
        match name {
            "custom" => Glyph::Custom,
            "day" => Glyph::Day,
            "night" => Glyph::Night,
            "dawn" => Glyph::Dawn,
            "dusk" => Glyph::Dusk,
            "coding" => Glyph::Coding,
            "reading" => Glyph::Reading,
            "movie" => Glyph::Movie,
            "gaming" => Glyph::Gaming,
            "work" => Glyph::Work,
            "presentation" => Glyph::Presentation,
            "photo" => Glyph::Photo,
            "eco" => Glyph::Eco,
            "focus" => Glyph::Focus,
            _ => Glyph::Monitor,
        }
    }
}

/// What one monitor's icon shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IconSpec {
    /// Monitor identity, also the source of the stable GUID.
    pub monitor: String,
    pub glyph: Glyph,
    /// Stable 1-based index, shown as a badge only when more than one monitor is controlled.
    pub index: usize,
    pub badges: bool,
}

/// Stable icon identity: the first 16 bytes of the SHA-256 of the monitor id.
///
/// Deriving it instead of generating a random GUID is what makes the icon survive a restart: the same
/// monitor keeps the same identity, and no duplicate icon is left behind by an older process.
pub fn icon_identity(monitor: &str) -> [u8; 16] {
    let digest = Sha256::digest(monitor.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    // Mark it as an RFC 4122 version 5 style name-based identifier. The value is not hashed MD5, so
    // it is only a marker of intent, never a claim of a standard UUID variant.
    bytes[6] = (bytes[6] & 0x0F) | 0x50;
    bytes[8] = (bytes[8] & 0x3F) | 0x80;
    bytes
}

/// The monitor part of a tooltip.
///
/// One controlled monitor with `tray.always_show_monitor_name = false` omits the name: the owner asked
/// for a label preference, and a single monitor needs no label to be identified. With several
/// controlled monitors the index and name are always shown, because an unlabelled icon would be
/// ambiguous.
pub fn monitor_label(index: usize, total: usize, name: &str, show_name: bool) -> String {
    if total > 1 {
        return format!("{index}/{total} {name}");
    }
    if show_name {
        return name.to_string();
    }
    String::new()
}

/// The tooltip for one icon: monitor label and the verified state, nothing else.
///
/// A percentage of brightness is not shown. It reads as a claim about the hardware that a stale cache
/// can get wrong, and the tooltip's job is to name the monitor and the profile.
pub fn tooltip(index: usize, total: usize, name: &str, show_name: bool, state: &str) -> String {
    let mut text = monitor_label(index, total, name, show_name);
    if !state.is_empty() {
        if !text.is_empty() {
            text.push_str(" - ");
        }
        text.push_str(state);
    }
    // The shell truncates at 127 characters plus a terminator.
    if text.chars().count() > 120 {
        text = text.chars().take(119).collect();
        text.push('…');
    }
    text
}

/// A 32-bit BGRA icon bitmap, top-down, premultiplied-free straight alpha.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    /// Four bytes per pixel, `B, G, R, A`, rows top to bottom.
    pub pixels: Vec<u8>,
}

impl Bitmap {
    fn new(size: u32) -> Bitmap {
        Bitmap {
            width: size,
            height: size,
            pixels: vec![0; (size * size * 4) as usize],
        }
    }

    /// Write one pixel with straight alpha, `(red, green, blue, alpha)`, replacing what was there.
    fn put(&mut self, x: i32, y: i32, colour: (u8, u8, u8), alpha: u8) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 || alpha == 0 {
            return;
        }
        let offset = ((y as u32 * self.width + x as u32) * 4) as usize;
        self.pixels[offset] = colour.2;
        self.pixels[offset + 1] = colour.1;
        self.pixels[offset + 2] = colour.0;
        self.pixels[offset + 3] = alpha;
    }

    /// One pixel as `(red, green, blue, alpha)`. Test-only: production code writes and hands the
    /// buffer to the shell without reading it back.
    #[cfg(test)]
    fn pixel(&self, x: i32, y: i32) -> Option<(u8, u8, u8, u8)> {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return None;
        }
        let offset = ((y as u32 * self.width + x as u32) * 4) as usize;
        Some((
            self.pixels[offset + 2],
            self.pixels[offset + 1],
            self.pixels[offset],
            self.pixels[offset + 3],
        ))
    }

    /// Number of pixels that are not fully transparent.
    pub fn painted(&self) -> usize {
        self.pixels.chunks(4).filter(|pixel| pixel[3] != 0).count()
    }

    /// True when at least one pixel carries a colour that is not a shade of grey.
    pub fn has_colour(&self) -> bool {
        self.pixels
            .chunks(4)
            .filter(|pixel| pixel[3] != 0)
            .any(|pixel| pixel[0] != pixel[1] || pixel[1] != pixel[2])
    }

    /// Number of pixels whose alpha is neither 0 nor 255: the antialiased edge of a shape.
    pub fn partial_alpha(&self) -> usize {
        self.pixels
            .chunks(4)
            .filter(|pixel| pixel[3] != 0 && pixel[3] != 255)
            .count()
    }
}

/// The colours of the built-in set.
///
/// These are original flat glyphs, not an emoji font and not vendor artwork: one silhouette and one
/// colour family per name, chosen so the shapes stay distinguishable in the notification area where
/// colour alone cannot be relied on. `docs/architecture.md` asked for monochrome; the owner overrode
/// that, and the reversal is recorded there with a date.
fn palette(glyph: Glyph) -> (u8, u8, u8) {
    match glyph {
        Glyph::Day => (0xF2, 0xA3, 0x2B),
        Glyph::Night => (0x5B, 0x6B, 0xD6),
        Glyph::Dawn => (0xF0, 0x82, 0x4A),
        Glyph::Dusk => (0x8B, 0x5C, 0xB5),
        Glyph::Coding => (0x2F, 0xB3, 0xA6),
        Glyph::Reading => (0xC9, 0x8B, 0x4B),
        Glyph::Movie => (0xD8, 0x4A, 0x4A),
        Glyph::Gaming => (0x4C, 0xAF, 0x50),
        Glyph::Work => (0x44, 0x8A, 0xEF),
        Glyph::Presentation => (0x76, 0x87, 0xA3),
        Glyph::Photo => (0xD4, 0x5B, 0xB0),
        Glyph::Eco => (0x3F, 0x9E, 0x4F),
        Glyph::Focus => (0x2A, 0xA7, 0xC7),
        Glyph::Monitor => (0x93, 0x9E, 0xAB),
        Glyph::Custom => (0xA5, 0x7B, 0xD6),
    }
}

/// The badge plate and its digits.
///
/// Opaque by design: a translucent plate over a coloured glyph would let the shape show through the
/// numeral, and the number is the only cue that tells two icons of the same profile apart.
const BADGE_PLATE: (u8, u8, u8) = (0x1B, 0x24, 0x2E);
const BADGE_TEXT: (u8, u8, u8) = (0xFF, 0xFF, 0xFF);

/// WCAG relative luminance of an sRGB colour, for the badge contrast test.
fn luminance(colour: (u8, u8, u8)) -> f32 {
    fn channel(value: u8) -> f32 {
        let value = value as f32 / 255.0;
        if value <= 0.039_28 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * channel(colour.0) + 0.7152 * channel(colour.1) + 0.0722 * channel(colour.2)
}

/// Contrast ratio between two opaque colours, `1.0` (identical) to `21.0` (black on white).
pub fn contrast_ratio(a: (u8, u8, u8), b: (u8, u8, u8)) -> f32 {
    let (light, dark) = {
        let (la, lb) = (luminance(a), luminance(b));
        if la >= lb {
            (la, lb)
        } else {
            (lb, la)
        }
    };
    (light + 0.05) / (dark + 0.05)
}

/// 3x5 digits, so a two-digit badge needs no separate artwork and no cap at nine monitors.
const DIGITS: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b010, 0b010, 0b010],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];

/// True when a point, relative to the glyph centre, lies inside the shape.
///
/// Separated from the rasteriser so the geometry can be sampled at sub-pixel positions for the
/// antialiased edge, and so a test can reason about a silhouette without walking a bitmap.
fn inside(glyph: Glyph, fx: f32, fy: f32, radius: f32, unit: f32) -> bool {
    match glyph {
        // A sun: a solid disk and eight rays, so it is not mistaken for a plain dot at 16 px. The
        // rays are short and thick on purpose; thin spokes disappear.
        Glyph::Day => {
            let disk = fx * fx + fy * fy <= (radius * 0.66).powi(2);
            let distance = (fx * fx + fy * fy).sqrt();
            let angle = fy.atan2(fx);
            let spoke = (angle.to_degrees() / 45.0).round() as i32;
            let offset = angle.to_degrees() - spoke as f32 * 45.0;
            let near_spoke = offset.abs() < 22.0;
            let ring = distance >= radius * 0.80 && distance <= radius;
            disk || (ring && near_spoke)
        }
        // A crescent: the disk minus a disk shifted up and right. The cut is generous enough that the
        // remaining body is a wide arc instead of a sliver.
        Glyph::Night => {
            let outer = fx * fx + fy * fy <= radius * radius;
            let cut = (fx - radius * 0.38).powi(2) + (fy + radius * 0.22).powi(2)
                <= (radius * 0.74).powi(2);
            outer && !cut
        }
        Glyph::Dawn | Glyph::Dusk => {
            let disk = fx * fx + fy * fy <= radius * radius;
            let horizon = fy > radius * 0.55;
            disk || horizon && fx.abs() <= radius
        }
        Glyph::Monitor => {
            let body = fx.abs() <= radius && fy.abs() <= radius * 0.72;
            let stand = fx.abs() <= unit * 1.2 && fy > radius * 0.72 && fy <= radius;
            let outline = fx.abs() > radius - unit * 1.2 || fy.abs() > radius * 0.72 - unit;
            (body && outline) || stand
        }
        Glyph::Custom => {
            // Sliders: two tracks with a knob each.
            let track = |ymid: f32, knob: f32| {
                (fy - ymid).abs() <= unit * 0.8 && fx.abs() <= radius
                    || (fx - knob).abs() <= unit * 1.4 && (fy - ymid).abs() <= unit * 1.6
            };
            track(-radius * 0.4, -radius * 0.3) || track(radius * 0.4, radius * 0.4)
        }
        Glyph::Coding => {
            // Two angle brackets: "< >" without a font.
            let arm = |sign: f32| {
                let slope = (fx * sign + radius * 0.15).abs();
                let stroke = slope <= radius * 0.18 && fy.abs() <= radius * 0.8 && fx * sign < 0.0;
                let cap = (fx - sign * radius * 0.35).abs() <= unit * 1.2 && fy.abs() <= radius * 0.16;
                stroke || cap
            };
            arm(-1.0) || arm(1.0)
        }
        Glyph::Reading => {
            // An open book: two pages with a spine between them.
            let pages = fy.abs() <= radius * 0.7 && fx.abs() <= radius;
            let spine = fx.abs() <= unit * 0.9;
            pages && !spine
        }
        Glyph::Movie => {
            let frame = fx.abs() <= radius && fy.abs() <= radius * 0.78;
            let border = fx.abs() > radius - unit * 1.4 || fy.abs() > radius * 0.78 - unit;
            let sprocket = ((fx / (radius * 0.5)).round() * radius * 0.5 - fx).abs() <= unit * 0.8
                && fy.abs() <= radius * 0.78;
            frame && (border || sprocket)
        }
        Glyph::Gaming => {
            // A controller: a rounded body with two grips.
            let body = fx.abs() <= radius && fy.abs() <= radius * 0.5;
            let grip = ((fx.abs() - radius * 0.8).powi(2) + (fy - radius * 0.6).powi(2))
                <= (radius * 0.35).powi(2);
            body || grip
        }
        Glyph::Work => {
            let body = fx.abs() <= radius && fy > -radius * 0.35 && fy <= radius * 0.75;
            let outline = fx.abs() > radius - unit * 1.4 || fy > radius * 0.75 - unit * 1.4;
            let handle = fx.abs() <= radius * 0.35 && fy <= -radius * 0.35 && fy > -radius * 0.75;
            (body && outline) || handle
        }
        Glyph::Presentation => {
            let board = fx.abs() <= radius && fy.abs() <= radius * 0.6;
            let border = fx.abs() > radius - unit * 1.4 || fy.abs() > radius * 0.6 - unit;
            let leg = (fx * 0.8).abs() <= unit && fy > radius * 0.6 && fy <= radius;
            (board && border) || leg
        }
        Glyph::Photo => {
            let body = fx.abs() <= radius && fy.abs() <= radius * 0.7;
            let lens = fx * fx + fy * fy <= (radius * 0.35).powi(2);
            let ring = (fx * fx + fy * fy <= (radius * 0.5).powi(2))
                && !(fx * fx + fy * fy <= (radius * 0.32).powi(2));
            body && (lens || ring)
        }
        Glyph::Eco => {
            // A leaf: an ellipse rotated by using a sheared coordinate.
            let sx = fx * 0.8 - fy * 0.4;
            let sy = fx * 0.4 + fy * 0.8;
            (sx * sx) / (radius * radius) + (sy * sy) / (radius * radius * 0.45) <= 1.0
        }
        Glyph::Focus => {
            // A target: two concentric rings.
            let outer = fx * fx + fy * fy <= radius * radius;
            let inner_hole = fx * fx + fy * fy <= (radius * 0.62).powi(2);
            let core = fx * fx + fy * fy <= (radius * 0.28).powi(2);
            (outer && !inner_hole) || core
        }
    }
}

/// The four sub-pixel samples per pixel, giving the edge a partial alpha instead of a staircase.
const SUBSAMPLES: [(f32, f32); 4] = [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)];

/// Render one icon: a coloured glyph, plus the numeric badge when several monitors are controlled.
///
/// Drawing instead of loading an asset keeps the icon set inside the source, which is what the
/// "no vendor logos, no emoji, no font dependency" rule needs, and it makes the geometry and the
/// colours testable.
pub fn render(glyph: Glyph, badge: Option<u32>, size: u32) -> Bitmap {
    let mut bitmap = Bitmap::new(size);
    let unit = (size as f32) / 16.0;
    let centre = (size as f32) / 2.0;
    // A badge needs room, so the glyph shrinks into the upper-left three quarters. Without a badge
    // the glyph fills the canvas: at 16 px every pixel counts, and art that covers two thirds of a
    // 16 px square reads as a speck in the notification area.
    let scale = if badge.is_some() { 0.72 } else { 1.0 };
    let radius = centre * 0.86 * scale;
    let cx = centre - if badge.is_some() { unit * 1.5 } else { 0.0 };
    let colour = palette(glyph);
    for y in 0..size as i32 {
        for x in 0..size as i32 {
            let mut hits = 0u32;
            for (sx, sy) in SUBSAMPLES {
                if inside(glyph, x as f32 + sx - cx, y as f32 + sy - centre, radius, unit) {
                    hits += 1;
                }
            }
            if hits > 0 {
                bitmap.put(x, y, colour, (hits * 255 / 4) as u8);
            }
        }
    }
    if let Some(value) = badge {
        draw_badge(&mut bitmap, value, unit);
    }
    bitmap
}

/// The badge: an opaque dark plate with white digits, in the bottom-right corner.
///
/// The plate is opaque so the numeral never competes with the shape underneath it, and the digit
/// colour has a contrast ratio of about 14:1 against the plate.
fn draw_badge(bitmap: &mut Bitmap, value: u32, unit: f32) {
    let digits: Vec<u32> = value
        .to_string()
        .chars()
        .filter_map(|character| character.to_digit(10))
        .collect();
    if digits.is_empty() {
        return;
    }
    let columns = (digits.len() * 4 - 1) as f32;
    let plate_width = (columns * unit + unit).max(unit * 4.0);
    let plate_height = 6.0 * unit;
    let x0 = bitmap.width as f32 - plate_width;
    let y0 = bitmap.height as f32 - plate_height;
    for y in y0 as i32..bitmap.height as i32 {
        for x in x0 as i32..bitmap.width as i32 {
            bitmap.put(x, y, BADGE_PLATE, 255);
        }
    }
    for (position, digit) in digits.iter().enumerate() {
        let left = x0 + unit + position as f32 * 4.0 * unit;
        let top = y0 + unit * 0.5;
        for (row, bits) in DIGITS[*digit as usize].iter().enumerate() {
            for column in 0..3 {
                if bits & (0b100 >> column) != 0 {
                    let px = left + column as f32 * unit;
                    let py = top + row as f32 * unit;
                    for dy in 0..unit.ceil() as i32 {
                        for dx in 0..unit.ceil() as i32 {
                            bitmap.put(px as i32 + dx, py as i32 + dy, BADGE_TEXT, 255);
                        }
                    }
                }
            }
        }
    }
}

/// The callbacks the shell invokes. Function pointers keep the window procedure non-generic.
pub struct Callbacks {
    pub user: *mut c_void,
    /// Cached live selection with immutable callback tokens. None means the writer is busy.
    pub selection: Option<fn(*mut c_void) -> Option<Vec<(usize, IconSpec)>>>,
    pub feedback_context: Option<fn(*mut c_void, usize)>,
    /// Tooltip text for the icon at this monitor slot.
    pub tooltip: fn(*mut c_void, usize) -> String,
    /// The user activated the icon at this slot.
    pub activate: fn(*mut c_void, usize, Activation),
    /// The user chose `Settings`.
    pub settings: fn(*mut c_void),
    /// The user chose `Exit`: stop the whole instance.
    pub exit: fn(*mut c_void),
    /// The rows the flyout shows for the monitor at this slot.
    pub flyout: fn(*mut c_void, usize) -> crate::win::flyout::Content,
    /// The user picked row `row` for the monitor at this slot. Must return without blocking.
    pub choose: fn(*mut c_void, usize, usize),
    /// The icon name of the profile this monitor is verified to be in, if any.
    pub glyph: fn(*mut c_void, usize) -> Option<String>,
    /// Why the last apply failed, for the row that reports it.
    pub failure: fn(*mut c_void) -> Option<String>,
    /// The values the settings window shows when it opens.
    pub settings_snapshot: fn(*mut c_void) -> crate::win::settings::Snapshot,
    /// Perform one settings action. False means the change was refused and must not be shown.
    pub settings_apply: fn(*mut c_void, crate::win::settings::Action) -> bool,
    /// Launch-at-logon registration is owned by the backend, never by the dialog.
    pub startup_apply: fn(*mut c_void, bool) -> bool,
}

// Test adapter is thread-local so parallel UI tests cannot intercept each other's shell calls.
#[cfg(test)]
thread_local! {
    static SHELL_ADAPTER: std::cell::Cell<Option<fn(u32, &NOTIFYICONDATAW) -> i32>> = const { std::cell::Cell::new(None) };
}

unsafe fn shell_notify(action: u32, data: &NOTIFYICONDATAW) -> i32 {
    #[cfg(test)]
    if let Some(adapter) = SHELL_ADAPTER.with(|adapter| adapter.get()) {
        return adapter(action, data);
    }
    Shell_NotifyIconW(action, data)
}

/// One installed icon.
struct Slot {
    shell_installed: bool,
    add_attempts: u8,
    identity: [u8; 16],
    uid: u32,
    /// Index into the caller's monitor list.
    monitor: usize,
    glyph: Glyph,
    badge: Option<u32>,
    icon: isize,
    size: i32,
    /// True when this icon's own `NIM_SETVERSION` call was accepted, so its callbacks arrive in the
    /// packed version-4 form. Negotiated per icon: one global flag cannot decode a set where one icon
    /// accepted version 4 and another did not.
    version_four: bool,
}

impl Drop for Slot {
    fn drop(&mut self) {
        unsafe {
            if self.icon != 0 {
                DestroyIcon(self.icon as *mut c_void);
                self.icon = 0;
            }
        }
    }
}

/// An installed set of icons and the hidden owner window behind them.
pub struct Tray {
    flyout_generation: usize,
    window: HWND,
    slots: Vec<Slot>,
    callbacks: Callbacks,
    taskbar_created: u32,
    installed: bool,
    /// Monitor id per slot, used by the log lines so a failure names the monitor.
    monitors: Vec<String>,
    /// The settings window, while it is open.
    settings: Option<Box<crate::win::settings::Settings>>,
    /// The one reusable flyout. Clicking another icon closes this and opens a new one for that
    /// monitor, which is what "a single reusable flyout" means in practice.
    flyout: Option<Box<crate::win::flyout::Flyout>>,
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            for slot in &self.slots {
                self.delete(slot);
            }
            if !self.window.is_null() {
                DestroyWindow(self.window);
                self.window = std::ptr::null_mut();
            }
        }
    }
}

unsafe extern "system" fn tray_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Adopt the owner.
    if message == 0x0081 {
        let create = &*(lparam as *const CREATESTRUCTW);
        SetWindowLongPtrW(window, GWLP_USERDATA, create.lpCreateParams as isize);
        return 1;
    }
    if message == 0x0082 {
        SetWindowLongPtrW(window, GWLP_USERDATA, 0);
        return 0;
    }
    // The window user data is the address of the owning `Tray`; reading it through any other type
    // would reinterpret the first bytes of that struct as a pointer.
    let tray = {
        let pointer = windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
            window,
            GWLP_USERDATA,
        ) as *mut Tray;
        pointer.as_mut()
    };
    let Some(tray) = tray else {
        return DefWindowProcW(window, message, wparam, lparam);
    };

    match message {
        m if m == tray.taskbar_created && m != 0 => {
            // Explorer restarted: every icon is gone, and the identity GUIDs are what let the shell
            // put them back in the same place instead of duplicating them.
            tray.readd_all();
            0
        }
        0x02E0 => {
            // WM_DPICHANGED: the taskbar moved to a display with another scale, so every icon is
            // rendered again at the size the shell now asks for. A stretched bitmap is not acceptable.
            tray.rebuild_for_dpi();
            0
        }
        CALLBACK_MESSAGE => {
            tray.sync_selection();
            // Two documented encodings exist, and which one arrives depends on what each icon's own
            // `NIM_SETVERSION` call achieved, so the decoder asks the icon table instead of guessing
            // from the message.
            let slots: Vec<(u32, bool)> = tray
                .slots
                .iter()
                .map(|slot| (slot.uid, slot.version_four))
                .collect();
            if let Some((uid, event)) = decode_callback(&slots, wparam, lparam) {
                tray.dispatch(event, uid);
            }
            0
        }
        STATE_CHANGED => {
            // One publication path: the coordinator said some state changed, so every surface that
            // shows state re-reads the same cached snapshot.
            tray.publish_state();
            0
        }
        0x0113 if wparam == PUBLICATION_RETRY => {
            windows_sys::Win32::UI::WindowsAndMessaging::KillTimer(window, PUBLICATION_RETRY);
            tray.publish_state();
            0
        }
        0x0113 if wparam == ICON_RETRY => {
            windows_sys::Win32::UI::WindowsAndMessaging::KillTimer(window, ICON_RETRY);
            // Refresh cached identities before retrying, so retired IDs are never resurrected.
            if tray.callbacks.selection.is_some() { tray.sync_selection(); }
            else { tray.retry_missing(); }
            0
        }
        SETTINGS_OPEN => {
            tray.open_settings();
            0
        }
        SETTINGS_REFRESH => {
            tray.refresh_settings();
            0
        }
        crate::win::flyout::OPEN => {
            // Programmatic show request. Shell gestures toggle synchronously in dispatch.
            tray.open_flyout(wparam as usize);
            0
        }
        crate::win::flyout::RESULT => {
            // 2 is pending; 0 verified, 1 failed and 3 acknowledged but unverified.
            if lparam == 2 {
                tray.flyout_pending(wparam as usize);
            } else {
                tray.flyout_result(wparam as usize, lparam);
            }
            0
        }
        OPERATION_RESULT => {
            let packed = lparam as usize;
            tray.operation_feedback(wparam, (packed >> 2).wrapping_sub(1), (packed & 3) as isize);
            0
        }
        0x0111 => {
            let command = (wparam & 0xFFFF) as usize;
            match command {
                MENU_SETTINGS => (tray.callbacks.settings)(tray.callbacks.user),
                MENU_EXIT => (tray.callbacks.exit)(tray.callbacks.user),
                _ => {}
            }
            0
        }
        0x0010 => {
            // The hidden window is never closed by the user, but a shutdown must still be clean.
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(window, message, wparam, lparam),
    }
}

impl Tray {
    /// Install one icon per spec. Returns `None` when the shell refuses the first addition, which is
    /// the honest signal that there is no notification area to talk to.
    pub fn install(specs: &[IconSpec], callbacks: Callbacks) -> Option<Box<Tray>> {
        crate::win::ui::init_dpi();
        // The shell sizes a notification-area icon for the taskbar's DPI, not for the display this
        // process happens to start on. `GetSystemMetrics` answers for the system DPI, which is the same
        // value on a single-DPI machine and wrong on a scaled one.
        let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForSystem() }.max(96);
        let size = unsafe {
            let scaled = windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(
                SM_CXSMICON,
                dpi,
            );
            if scaled > 0 {
                scaled
            } else {
                GetSystemMetrics(SM_CXSMICON)
            }
        }
        .max(16);
        let mut tray = Box::new(Tray {
            flyout_generation: 0,
            window: std::ptr::null_mut(),
            slots: Vec::new(),
            callbacks,
            taskbar_created: 0,
            installed: false,
            monitors: specs.iter().map(|spec| spec.monitor.clone()).collect(),
            settings: None,
            flyout: None,
        });
        unsafe {
            let class_name = to_wide(ICON_CLASS);
            let mut class: WNDCLASSEXW = std::mem::zeroed();
            class.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
            class.lpfnWndProc = Some(tray_proc);
            class.hInstance = GetModuleHandleW(std::ptr::null());
            class.hCursor = LoadCursorW(std::ptr::null_mut(), 32512 as *const u16);
            class.lpszClassName = class_name.as_ptr();
            let _ = RegisterClassExW(&class);

            let title = to_wide("broiler");
            // A hidden top-level window, not a message-only one: broadcast notifications such as
            // TaskbarCreated only reach top-level windows.
            let window = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                &*tray as *const Tray as *mut c_void,
            );
            if window.is_null() {
                std::mem::forget(class_name);
                crate::log_error!("the tray owner window could not be created");
                return None;
            }
            std::mem::forget(class_name);
            tray.window = window;

            let created = to_wide("TaskbarCreated");
            tray.taskbar_created = RegisterWindowMessageW(created.as_ptr());

            let total = specs.len();
            for (position, spec) in specs.iter().enumerate() {
                let badge = if total > 1 && spec.badges {
                    Some(spec.index as u32)
                } else {
                    None
                };
                let identity = icon_identity(&spec.monitor);
                let slot = Slot {
                    shell_installed: false,
                    add_attempts: 0,
                    identity,
                    uid: (position + 1) as u32,
                    monitor: position,
                    glyph: spec.glyph,
                    badge,
                    icon: 0,
                    size,
                    version_four: false,
                };
                tray.slots.push(slot);
                let index = tray.slots.len() - 1;
                if !tray.add(index) {
                    // A shell that refuses an icon must not leave a half-installed tray behind.
                    return None;
                }
            }
            tray.installed = true;
        }
        tray.installed.then_some(tray)
    }

    /// Add the icon at `index` and set the version-4 behaviour on it.
    unsafe fn add(&mut self, index: usize) -> bool {
        self.slots[index].add_attempts += 1;
        self.slots[index].shell_installed = false;
        self.slots[index].version_four = false;
        let slot = &self.slots[index];
        let icon = match render_icon(slot.glyph, slot.badge, slot.size as u32) {
            Some(icon) => icon,
            None => {
                crate::log_error!("the icon bitmap for slot {index} could not be created");
                return false;
            }
        };
        if self.slots[index].icon != 0 {
            DestroyIcon(self.slots[index].icon as *mut c_void);
        }
        self.slots[index].icon = icon;
        let mut data = self.data(index, NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_GUID | NIF_SHOWTIP);
        data.uCallbackMessage = CALLBACK_MESSAGE;
        data.hIcon = icon as *mut c_void;
        let tooltip = (self.callbacks.tooltip)(self.callbacks.user, self.slots[index].monitor);
        fill(&mut data.szTip, &tooltip);
        if shell_notify(NIM_ADD, &data) == 0 {
            crate::log_error!("the shell refused icon {index} (NIM_ADD)");
            return false;
        }
        self.slots[index].shell_installed = true;
        // Required after every addition, including one after an Explorer restart. A shell that
        // refuses it still shows the icon, so the refusal only downgrades this icon's callback format
        // instead of discarding a working icon: `decode_callback` routes both encodings.
        let version_four = self.request_version_four(index);
        self.slots[index].version_four = version_four;
        if !version_four {
            crate::log_info!(
                "the shell did not accept the version-4 callback behaviour for icon {index}; \
                 this icon keeps the legacy callback encoding"
            );
        }
        crate::log_info!(
            "icon {index} installed for {}",
            self.monitors.get(self.slots[index].monitor).cloned().unwrap_or_default()
        );
        true
    }

    /// Delete the icon of one slot, if it is installed.
    unsafe fn delete(&self, slot: &Slot) {
        if !slot.shell_installed {
            return;
        }
        let data = self.data_for(slot, NIF_GUID);
        shell_notify(NIM_DELETE, &data);
    }

    /// Re-add everything after an Explorer restart.
    fn readd_all(&mut self) {
        for slot in &mut self.slots {
            // Explorer loses its copy, not our owned HICON; add destroys our old handle.
            slot.shell_installed = false;
            slot.version_four = false;
            slot.add_attempts = 0;
        }
        if self.callbacks.selection.is_some() { self.sync_selection(); }
        else { self.retry_missing(); }
    }

    /// One bounded shell attempt per missing slot per pass; no hardware waits or sleeps.
    fn retry_missing(&mut self) {
        if !self.installed { return; }
        for index in 0..self.slots.len() {
            if !self.slots[index].shell_installed && self.slots[index].add_attempts < MAX_ADD_ATTEMPTS {
                let added = unsafe { self.add(index) };
                if !added && self.slots[index].add_attempts == MAX_ADD_ATTEMPTS {
                    crate::log_error!("tray icon {} exhausted its shell-add retry budget; Explorer recovery resets it", self.slots[index].monitor);
                }
            }
        }
        if !self.window.is_null() { unsafe {
            if self.slots.iter().any(|slot| !slot.shell_installed && slot.add_attempts < MAX_ADD_ATTEMPTS) {
                windows_sys::Win32::UI::WindowsAndMessaging::SetTimer(self.window, ICON_RETRY, 500, None);
            } else {
                windows_sys::Win32::UI::WindowsAndMessaging::KillTimer(self.window, ICON_RETRY);
            }
        } }
    }

    /// Ask the shell for the version-4 callback behaviour on one icon.
    ///
    /// The documented contract for `NIM_SETVERSION` is narrow: call it after every `NIM_ADD`, identify
    /// the icon the way the addition identified it, and read `FALSE` as "this version is not
    /// supported". `cbSize` is the size of the structure this SDK defines; the version-2 and version-3
    /// sizes are documented for older `Shell32.dll` versions, not for this one, so no truncated size
    /// and no delayed retry is needed or claimed. The API does not promise `GetLastError` for this
    /// call, so no error code is reported.
    unsafe fn request_version_four(&mut self, index: usize) -> bool {
        let mut version = self.data(index, NIF_GUID);
        version.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        shell_notify(NIM_SETVERSION, &version) != 0
    }

    /// Update one tooltip, for a state change that matters to the user.
    pub fn set_tooltip(&mut self, monitor: usize, text: &str) {
        if let Some(index) = self.slots.iter().position(|slot| slot.monitor == monitor) {
            unsafe {
                let mut data = self.data(index, NIF_TIP | NIF_SHOWTIP | NIF_GUID);
                fill(&mut data.szTip, text);
                shell_notify(NIM_MODIFY, &data);
            }
        }
    }

    /// How many icons are installed. Used by tests and by the startup log.
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    fn data(&self, index: usize, flags: u32) -> NOTIFYICONDATAW {
        self.data_for(&self.slots[index], flags)
    }

    fn data_for(&self, slot: &Slot, flags: u32) -> NOTIFYICONDATAW {
        let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = self.window;
        data.uID = slot.uid;
        data.uFlags = flags;
        data.guidItem = guid(slot.identity);
        data
    }

    fn dispatch(&mut self, event: u32, uid: u32) {
        let Some(slot) = self.slots.iter().find(|slot| slot.uid == uid) else {
            return;
        };
        let monitor = slot.monitor;
        let negotiated = slot.version_four;
        if let Some(activation) = activation_for(event, negotiated) {
            // Toggle synchronously at the shell callback boundary. Queuing an OPEN via the
            // callback loses the distinction between this gesture and a CLI show request, and
            // permits another press/publication to overtake the toggle.
            if (self.callbacks.settings_snapshot)(self.callbacks.user).left_click
                == crate::config::settings::LeftClick::Flyout {
                self.toggle_flyout(monitor);
            } else {
                (self.callbacks.activate)(self.callbacks.user, monitor, activation);
            }
        } else if opens_menu(event, negotiated) {
            unsafe { self.show_menu() };
        }
    }

    /// The right-click menu, with exactly the two documented commands.
    unsafe fn show_menu(&mut self) {
        // A right-click can also deactivate a flyout over its anchor. It is not a toggle callback.
        self.flyout = None;
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        for (command, label) in menu_items() {
            let text = to_wide(label);
            AppendMenuW(menu, MF_STRING, command, text.as_ptr());
        }

        let mut point = POINT { x: 0, y: 0 };
        GetCursorPos(&mut point);
        // Without taking the foreground the menu survives the first click elsewhere.
        SetForegroundWindow(self.window);
        let command = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            0,
            self.window,
            std::ptr::null(),
        );
        let _ = DestroyMenu(menu);
        PostMessageW(self.window, 0x0000, 0, 0);
        match command as usize {
            MENU_SETTINGS => (self.callbacks.settings)(self.callbacks.user),
            MENU_EXIT => (self.callbacks.exit)(self.callbacks.user),
            _ => {}
        }
    }

    /// Run the message loop until the window quits.
    ///
    /// A modeless dialog does not get its keyboard semantics from `DispatchMessage` alone: Tab, the
    /// default button and Escape come from `IsDialogMessage`, which is why the open settings window is
    /// offered every message before it is dispatched. Without this call a dialog looks native and
    /// behaves like a dead form.
    pub fn run(&mut self) -> i32 {
        let mut message: windows_sys::Win32::UI::WindowsAndMessaging::MSG =
            unsafe { std::mem::zeroed() };
        loop {
            let result = unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) };
            if result == 0 {
                return message.wParam as i32;
            }
            if result == -1 {
                return 1;
            }
            let settings_window = self
                .settings
                .as_ref()
                .filter(|settings| settings.is_open())
                .map(|settings| settings.window_id() as windows_sys::Win32::Foundation::HWND)
                .unwrap_or(std::ptr::null_mut());
            if !settings_window.is_null()
                && unsafe { IsDialogMessageW(settings_window, &message) } != 0
            {
                continue;
            }
            // Escape belongs to the flyout, but the list view holds the keyboard focus, so the key
            // arrives addressed to the control rather than to the popup. The window procedure would
            // never see it; the loop has to close the popup here.
            if message.message == 0x0100 && message.wParam == 0x1B {
                let dismissed = match self.flyout.as_ref() {
                    Some(flyout) => flyout.dismiss_from(message.hwnd),
                    None => false,
                };
                if dismissed {
                    continue;
                }
            }
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }

    /// Re-render every icon at the size the shell asks for at the current DPI.
    pub fn rebuild_for_dpi(&mut self) {
        let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForSystem() }.max(96);
        let size = unsafe {
            let scaled = windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXSMICON, dpi);
            if scaled > 0 {
                scaled
            } else {
                GetSystemMetrics(SM_CXSMICON)
            }
        }
        .max(16);
        if self.slots.first().map(|slot| slot.size) == Some(size) {
            return;
        }
        for index in 0..self.slots.len() {
            self.slots[index].size = size;
            let glyph = self.slots[index].glyph;
            let badge = self.slots[index].badge;
            if let Some(icon) = render_icon(glyph, badge, size as u32) {
                let mut data = self.data(index, NIF_ICON | NIF_GUID);
                data.hIcon = icon as *mut c_void;
                if unsafe { shell_notify(NIM_MODIFY, &data) } != 0 {
                    unsafe { DestroyIcon(self.slots[index].icon as *mut c_void) };
                    self.slots[index].icon = icon;
                } else {
                    unsafe { DestroyIcon(icon as *mut c_void) };
                }
            }
        }
        crate::log_info!("icons re-rendered at {size} px for {dpi} DPI");
    }

    /// Show the settings window, replacing one that is already open.
    ///
    /// Modeless, so the instance keeps serving while it is open; the window reports every action back
    /// through the callbacks and never writes a setting itself.
    pub fn open_settings(&mut self) {
        if let Some(open) = self.settings.as_ref() {
            if open.is_open() {
                // Bring the existing window forward instead of stacking a second one.
                let window = open.window_id() as windows_sys::Win32::Foundation::HWND;
                unsafe {
                    if windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(window) != 0 {
                        windows_sys::Win32::UI::WindowsAndMessaging::ShowWindow(
                            window,
                            windows_sys::Win32::UI::WindowsAndMessaging::SW_RESTORE,
                        );
                    }
                    windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(window)
                };
                return;
            }
        }
        let snapshot = (self.callbacks.settings_snapshot)(self.callbacks.user);
        self.settings = crate::win::settings::Settings::open(
            self.window,
            &snapshot,
            self.callbacks.user,
            self.callbacks.settings_snapshot,
            self.callbacks.settings_apply,
        );
        if let Some(settings) = self.settings.as_mut() {
            settings.set_startup_handler(self.callbacks.startup_apply);
        } else {
            crate::log_error!("the settings window could not be created");
        }
    }

    /// Update the open settings window from the current state.
    pub fn refresh_settings(&mut self) {
        let Some(window) = self.settings.as_mut() else {
            return;
        };
        if !window.is_open() {
            self.settings = None;
            return;
        }
        let snapshot = (self.callbacks.settings_snapshot)(self.callbacks.user);
        window.set_snapshot(&snapshot);
    }

    /// Consume one completed shell gesture, including a popup hidden by prior deactivation.
    fn toggle_flyout(&mut self, slot: usize) {
        if self.flyout.as_ref().is_some_and(|flyout| flyout.target() == slot && flyout.is_open()) {
            self.flyout = None;
        } else {
            self.open_flyout(slot);
        }
    }

    /// Show (never toggle) the profile flyout, reusing the existing popup for this target.
    /// Other targets replace it; the shell icon rectangle supplies its anchor.
    pub fn open_flyout(&mut self, slot: usize) {
        self.sync_selection();
        let Some(entry) = self.slots.iter().find(|entry| entry.monitor == slot) else {
            return;
        };
        // OPEN is a show request, not a mouse toggle. Re-show the existing popup even when
        // deactivation hid it; only an actual shell gesture is allowed to toggle it closed.
        if let Some(flyout) = self.flyout.as_ref().filter(|flyout| flyout.target() == slot && flyout.is_open()) {
            if !cfg!(test) { unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::ShowWindow(flyout.window_id() as HWND,
                    windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOW);
                SetForegroundWindow(flyout.window_id() as HWND);
            } }
            return;
        }
        let anchor = self.icon_rect(entry);
        let content = (self.callbacks.flyout)(self.callbacks.user, slot);
        self.flyout = None;
        self.flyout_generation = self.flyout_generation.checked_add(1).expect("flyout identity exhausted");
        if let Some(bind) = self.callbacks.feedback_context { bind(self.callbacks.user, self.flyout_generation); }
        self.flyout = crate::win::flyout::Flyout::open(
            self.window,
            anchor,
            content,
            slot,
            self.callbacks.user,
            self.callbacks.choose,
        );
        if self.flyout.is_none() {
            crate::log_error!("the profile flyout could not be created for slot {slot}");
        }
    }

    /// Show that a row's apply is in flight, in the status area.
    ///
    /// The row's own text and marker do not change: a profile name must not be rewritten because an
    /// operation started, and the marker states what is true, not what was requested.
    pub fn flyout_pending(&mut self, row: usize) {
        // Pending must reach the notification area even when no popup is open.
        for index in 0..self.slots.len() {
            let monitor = self.slots[index].monitor;
            self.refresh_icon(monitor);
            self.refresh_tooltip(monitor);
        }
        let (slot, open) = match self.flyout.as_ref() {
            Some(flyout) => (flyout.target(), flyout.is_open()),
            None => return,
        };
        if !open {
            self.flyout = None;
            return;
        }
        if let Some(flyout) = self.flyout.as_mut() {
            flyout.set_state(row, crate::win::flyout::State::Pending);
        }
        self.refresh_icon(slot);
    }

    /// Report the outcome of a click back into the open flyout, then refresh what the icon claims.
    ///
    /// The marker is never set here from the click: it is re-read from the coordinator's current
    /// snapshot, so a successful apply and a read-only match both show the truth and a refused one
    /// shows the reason in the status area.
    pub fn flyout_result(&mut self, row: usize, outcome: isize) {
        self.publish_state();
        let Some(flyout) = self.flyout.as_ref() else {
            return;
        };
        if !flyout.is_open() {
            self.flyout = None;
            return;
        }
        if outcome == 1 {
            let reason = (self.callbacks.failure)(self.callbacks.user)
                .unwrap_or_else(|| String::from("the coordinator refused the profile"));
            if let Some(flyout) = self.flyout.as_mut() {
                if row == usize::MAX { flyout.set_status(&format!("Failed: {reason}")); }
                else { flyout.set_state(row, crate::win::flyout::State::Failed(reason)); }
            }
        }
        if outcome == 3 {
            if let Some(flyout) = self.flyout.as_mut() {
                flyout.set_status("Writes acknowledged, but readback did not match (unverified).");
            }
        }
    }

    fn operation_feedback(&mut self, generation: usize, row: usize, outcome: isize) {
        self.sync_selection();
        if generation != self.flyout_generation {
            self.publish_state();
            return;
        }
        if outcome == 2 { self.flyout_pending(row); } else { self.flyout_result(row, outcome); }
    }

    /// Update every surface that shows state, after one publication from the coordinator.
    ///
    /// This is the only place a completed operation becomes visible. It is called from the tray's own
    /// `STATE_CHANGED` handler, which the coordinator posts for a GUI click, a CLI command, a cycle, a
    /// reload, a settings write or a selection change, so no path can update one surface and forget
    /// another.
    pub fn publish_state(&mut self) {
        self.sync_selection();
        for index in 0..self.slots.len() {
            let monitor = self.slots[index].monitor;
            self.refresh_icon(monitor);
            self.refresh_tooltip(monitor);
        }
        self.refresh_flyout();
        // Reading the snapshot keeps the cached click behaviour current even when no settings window is
        // open; it is the one place the UI already asks the coordinator for the stored settings.
        let _ = (self.callbacks.settings_snapshot)(self.callbacks.user);
        self.refresh_settings();
    }

    /// Replace retired callback identities before accepting queued OPEN or shell work.
    fn sync_selection(&mut self) {
        let Some(read) = self.callbacks.selection else { return; };
        let Some(specs) = read(self.callbacks.user) else {
            if !self.window.is_null() { unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::SetTimer(self.window, PUBLICATION_RETRY, 50, None);
            } }
            return;
        };
        if self.slots.len() == specs.len() && self.slots.iter().zip(&specs)
            .all(|(slot, (token, spec))| slot.monitor == *token && slot.identity == icon_identity(&spec.monitor)
                && slot.badge == if spec.badges { Some(spec.index as u32) } else { None }) {
            self.retry_missing();
            return;
        }
        self.flyout = None;
        let size = self.slots.first().map(|slot| slot.size).unwrap_or(16);
        let mut previous = std::mem::take(&mut self.slots);
        for slot in &previous {
            if !specs.iter().any(|(token, spec)| slot.monitor == *token && slot.identity == icon_identity(&spec.monitor)) {
                unsafe { self.delete(slot); }
            }
        }
        self.monitors.clear();
        for (token, spec) in specs {
            // V4 truncates uID to 16 bits. Exhaustion refuses new icons instead of aliasing old work.
            let Some(uid) = token.checked_add(1).and_then(|uid| u16::try_from(uid).ok()) else {
                crate::log_error!("tray callback identity space exhausted; refusing a new icon");
                continue;
            };
            if self.monitors.len() <= token { self.monitors.resize(token + 1, String::new()); }
            self.monitors[token] = spec.monitor.clone();
            if let Some(index) = previous.iter().position(|slot| slot.monitor == token && slot.identity == icon_identity(&spec.monitor)) {
                let mut slot = previous.remove(index);
                let badge = if spec.badges { Some(spec.index as u32) } else { None };
                if slot.badge != badge {
                    if !slot.shell_installed {
                        slot.badge = badge;
                    } else if let Some(icon) = render_icon(slot.glyph, badge, slot.size as u32) {
                        let mut data = self.data_for(&slot, NIF_ICON | NIF_GUID);
                        data.hIcon = icon as *mut c_void;
                        if unsafe { shell_notify(NIM_MODIFY, &data) } != 0 {
                            unsafe { DestroyIcon(slot.icon as *mut c_void); }
                            slot.icon = icon;
                            slot.badge = badge;
                        } else {
                            unsafe { DestroyIcon(icon as *mut c_void); }
                        }
                    }
                }
                self.slots.push(slot);
                continue;
            }
            self.slots.push(Slot { shell_installed: false, add_attempts: 0, identity: icon_identity(&spec.monitor), uid: uid as u32,
                monitor: token, glyph: spec.glyph, badge: if spec.badges { Some(spec.index as u32) } else { None },
                icon: 0, size, version_four: false });
        }
        self.retry_missing();
    }

    /// Bring the open flyout in line with the state the icons read.
    ///
    /// Rows are matched by profile id, so a reproduced row keeps the marker the coordinator reports
    /// instead of the marker of whatever the user clicked last.
    pub fn refresh_flyout(&mut self) {
        let Some(flyout) = self.flyout.as_mut() else {
            return;
        };
        if !flyout.is_open() {
            self.flyout = None;
            return;
        }
        let slot = flyout.target();
        let content = (self.callbacks.flyout)(self.callbacks.user, slot);
        if !flyout.sync(&content) {
            // A reload changed row identities; stale labels must not dispatch current row indices.
            self.flyout = None;
        }
    }

    /// Redraw the icon for a slot from the profile the caller verifies.
    ///
    /// The glyph only changes after a verified apply, so the icon never advertises a profile the
    /// hardware did not confirm.
    pub fn refresh_icon(&mut self, slot: usize) {
        let Some(index) = self.slots.iter().position(|entry| entry.monitor == slot) else {
            return;
        };
        let name = (self.callbacks.glyph)(self.callbacks.user, slot);
        let glyph = name
            .as_deref()
            .map(Glyph::from_name)
            .unwrap_or(Glyph::Monitor);
        let (badge, size, uid, identity) = {
            let entry = &self.slots[index];
            (entry.badge, entry.size, entry.uid, entry.identity)
        };
        if self.slots[index].glyph == glyph {
            return;
        }
        let Some(icon) = render_icon(glyph, badge, size as u32) else {
            return;
        };
        let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = self.window;
        data.uID = uid;
        // The icon was added under its GUID, so every later call must name it the same way.
        data.uFlags = NIF_ICON | NIF_GUID;
        data.hIcon = icon as *mut c_void;
        data.guidItem = guid(identity);
        if unsafe { shell_notify(NIM_MODIFY, &data) } != 0 {
            unsafe { DestroyIcon(self.slots[index].icon as *mut c_void) };
            self.slots[index].icon = icon;
            self.slots[index].glyph = glyph;
        } else {
            unsafe { DestroyIcon(icon as *mut c_void) };
        }
    }

    /// Recompute the tooltip for a slot from the caller's view of the monitor.
    pub fn refresh_tooltip(&mut self, slot: usize) {
        let text = (self.callbacks.tooltip)(self.callbacks.user, slot);
        self.set_tooltip(slot, &text);
    }

    /// The icon's screen rectangle, for anchoring the flyout.
    fn icon_rect(&self, slot: &Slot) -> Option<RECT> {
        let mut identifier: NOTIFYICONIDENTIFIER = unsafe { std::mem::zeroed() };
        identifier.cbSize = std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32;
        identifier.hWnd = self.window;
        identifier.uID = slot.uid;
        identifier.guidItem = guid(slot.identity);
        let mut rect: RECT = unsafe { std::mem::zeroed() };
        let result = unsafe { Shell_NotifyIconGetRect(&identifier, &mut rect) };
        if result < 0 {
            return None;
        }
        Some(rect)
    }

    /// The owner window, as a number so another thread can post to it.
    ///
    /// Posting a message to a window is safe from any thread; a message loop only ever runs on the
    /// thread that owns it.
    pub fn window_id(&self) -> isize {
        self.window as isize
    }

    /// End the message loop from anywhere, including another thread.
    pub fn quit(&self) {
        unsafe {
            if !self.window.is_null() {
                PostMessageW(self.window, 0x0010, 0, 0);
            }
        }
    }
}

/// Compose one icon and hand it to the shell as an `HICON`.
fn render_icon(glyph: Glyph, badge: Option<u32>, size: u32) -> Option<isize> {
    let bitmap = render(glyph, badge, size);
    unsafe {
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = bitmap.width as i32;
        // A negative height requests a top-down bitmap, matching the pixel order above.
        info.bmiHeader.biHeight = -(bitmap.height as i32);
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB as u32;

        let mut bits: *mut c_void = std::ptr::null_mut();
        let color: HBITMAP = CreateDIBSection(
            std::ptr::null_mut(),
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        );
        if color.is_null() || bits.is_null() {
            return None;
        }
        std::ptr::copy_nonoverlapping(
            bitmap.pixels.as_ptr(),
            bits as *mut u8,
            bitmap.pixels.len(),
        );

        // A 32-bit colour bitmap with alpha needs no mask image beyond a zeroed one.
        let mask = windows_sys::Win32::Graphics::Gdi::CreateBitmap(
            bitmap.width as i32,
            bitmap.height as i32,
            1,
            1,
            std::ptr::null(),
        );
        let mut icon_info: ICONINFO = std::mem::zeroed();
        icon_info.fIcon = 1;
        icon_info.hbmColor = color;
        icon_info.hbmMask = mask;
        let icon = CreateIconIndirect(&icon_info);
        DeleteObject(color as *mut c_void);
        if !mask.is_null() {
            DeleteObject(mask as *mut c_void);
        }
        if icon.is_null() {
            return None;
        }
        Some(icon as isize)
    }
}

/// Read a tray callback in whichever encoding the icon that sent it negotiated.
///
/// `slots` is `(icon id, version-4 accepted)` per installed icon. Under version 4 the shell packs the
/// notification event into `LOWORD(lParam)` and the icon id into `HIWORD(lParam)`; without it, the icon
/// id is in `wParam` and `lParam` is the raw mouse or keyboard message. Because each icon has exactly
/// one negotiated encoding, the two readings can never both be valid for the same message, so a mixed
/// set is decided per icon and no activation is delivered twice.
fn decode_callback(slots: &[(u32, bool)], wparam: usize, lparam: isize) -> Option<(u32, u32)> {
    let packed = lparam as u32;
    let packed_event = packed & 0xFFFF;
    let packed_uid = packed >> 16;
    let legacy_uid = wparam as u32;

    if slots
        .iter()
        .any(|(uid, version_four)| *uid == packed_uid && *version_four)
    {
        return Some((packed_uid, packed_event));
    }
    if slots
        .iter()
        .any(|(uid, version_four)| *uid == legacy_uid && !*version_four)
    {
        return Some((legacy_uid, packed));
    }
    None
}

/// Which activation one callback event means, given what this icon's own version negotiation achieved.
///
/// One physical click delivers several events: with version 4 the shell sends `WM_LBUTTONDOWN`,
/// `WM_LBUTTONUP` and `NIN_SELECT` for the same press, which is an observed fact on this machine, not
/// an inference. Reacting to each of them opened the flyout three times and would have applied a
/// profile three times, so exactly one event per encoding counts as the primary activation and the
/// rest are ignored.
pub fn activation_for(event: u32, version_four: bool) -> Option<Activation> {
    let primary = if version_four {
        matches!(event, NIN_SELECT | NIN_KEYSELECT)
    } else {
        matches!(event, WM_LBUTTONUP | NIN_KEYSELECT)
    };
    if primary {
        return Some(Activation::Primary);
    }
    // DBLCLK is the second mouse-down, not an additional completed gesture. Its subsequent
    // UP (legacy) / SELECT (v4) already activates once. Counting both causes close/reopen.
    if event == WM_LBUTTONDBLCLK { return None; }
    None
}

/// Whether one callback event is the request for the context menu, by the same rule.
pub fn opens_menu(event: u32, version_four: bool) -> bool {
    if version_four {
        event == WM_CONTEXTMENU
    } else {
        matches!(event, WM_RBUTTONUP | WM_CONTEXTMENU)
    }
}

fn guid(bytes: [u8; 16]) -> windows_sys::core::GUID {
    windows_sys::core::GUID {
        data1: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        data2: u16::from_le_bytes([bytes[4], bytes[5]]),
        data3: u16::from_le_bytes([bytes[6], bytes[7]]),
        data4: [
            bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
        ],
    }
}

/// Copy `text` into a fixed NUL-terminated field, truncating at a character boundary.
fn fill(field: &mut [u16], text: &str) {
    let encoded: Vec<u16> = text.encode_utf16().take(field.len() - 1).collect();
    field[..encoded.len()].copy_from_slice(&encoded);
    field[encoded.len()] = 0;
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        static SHELL_CALLS: std::cell::RefCell<Vec<(u32, u32)>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    struct FakeShell;
    impl Drop for FakeShell {
        fn drop(&mut self) { SHELL_ADAPTER.with(|adapter| adapter.set(None)); }
    }
    fn fake_shell() -> FakeShell {
        SHELL_CALLS.with(|calls| calls.borrow_mut().clear());
        SHELL_ADAPTER.with(|adapter| adapter.set(Some(|action, data| {
            SHELL_CALLS.with(|calls| {
                let mut calls = calls.borrow_mut();
                let fail = action == NIM_ADD && !calls.contains(&(action, data.uID));
                calls.push((action, data.uID));
                i32::from(!fail)
            })
        })));
        FakeShell
    }
    fn retry_fixture(specs: &mut Vec<(usize, IconSpec)>) -> Tray {
        Tray { flyout_generation: 0, window: std::ptr::null_mut(), slots: Vec::new(),
            taskbar_created: 0, installed: true, monitors: Vec::new(), settings: None, flyout: None,
            callbacks: Callbacks {
                user: (specs as *mut Vec<(usize, IconSpec)>).cast(),
                selection: Some(|user| Some(unsafe { &*(user as *const Vec<(usize, IconSpec)>) }.clone())),
                feedback_context: None, tooltip: |_, _| String::new(), activate: |_, _, _| {},
                settings: |_| {}, exit: |_| {}, flyout: |_, _| panic!("unused"), choose: |_, _, _| {},
                glyph: |_, _| None, failure: |_| None,
                settings_snapshot: |_| crate::win::settings::Snapshot { left_click: crate::config::settings::LeftClick::Cycle,
                    always_show_monitor_name: false, monitors: 0, profiles: 0, start_at_logon: false },
                settings_apply: |_, _| false, startup_apply: |_, _| false,
            } }
    }
    fn retry_spec(token: usize) -> (usize, IconSpec) {
        (token, IconSpec { monitor: format!("fake-{token}"), glyph: Glyph::Monitor,
            index: token + 1, badges: false })
    }

    #[test]
    fn failed_shell_add_retries_identical_topology() {
        let _shell = fake_shell();
        let mut specs = vec![retry_spec(0)];
        let mut tray = retry_fixture(&mut specs);
        tray.sync_selection();
        tray.sync_selection();
        let adds = SHELL_CALLS.with(|calls| calls.borrow().iter().filter(|call| **call == (NIM_ADD, 1)).count());
        assert_eq!(adds, 2, "unchanged topology must retry a refused NIM_ADD");
        tray.sync_selection();
        assert_eq!(SHELL_CALLS.with(|calls| calls.borrow().iter().filter(|call| **call == (NIM_ADD, 1)).count()), 2,
            "a successful addition must stop retries");
    }

    #[test]
    fn shell_retry_timer_recovers_and_never_retries_retired_ids() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PeekMessageW, HWND_MESSAGE, PM_REMOVE, WM_TIMER};
        let _shell = fake_shell();
        let mut specs = vec![retry_spec(0)];
        let mut tray = retry_fixture(&mut specs);
        let class = to_wide("STATIC");
        tray.window = unsafe { CreateWindowExW(0, class.as_ptr(), class.as_ptr(), 0, 0, 0, 0, 0,
            HWND_MESSAGE, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null()) };
        assert!(!tray.window.is_null());
        unsafe { SetWindowLongPtrW(tray.window, GWLP_USERDATA, &mut tray as *mut Tray as isize); }
        tray.sync_selection();
        assert!(!tray.slots[0].shell_installed);
        std::thread::sleep(std::time::Duration::from_millis(550));
        let mut message = unsafe { std::mem::zeroed() };
        assert_ne!(unsafe { PeekMessageW(&mut message, tray.window, WM_TIMER, WM_TIMER, PM_REMOVE) }, 0);
        assert_eq!(message.wParam, ICON_RETRY);
        unsafe { tray_proc(tray.window, message.message, message.wParam, message.lParam); }
        assert!(tray.slots[0].shell_installed);
        // A second missing identity retires before its queued timer reaches the host.
        specs.push(retry_spec(1));
        tray.sync_selection();
        assert!(!tray.slots[1].shell_installed);
        specs.pop();
        unsafe { tray_proc(tray.window, WM_TIMER, ICON_RETRY, 0); }
        assert_eq!(tray.slots.len(), 1);
        SHELL_CALLS.with(|calls| {
            let calls = calls.borrow();
            assert_eq!(calls.iter().filter(|call| **call == (NIM_ADD, 2)).count(), 1);
            assert_eq!(calls.iter().filter(|call| **call == (NIM_ADD, 1)).count(), 2,
                "surviving installed icons must not be deleted and re-added");
            assert!(!calls.contains(&(NIM_DELETE, 1)));
        });
    }

    #[test]
    fn explorer_recovery_retries_a_refused_add_and_renegotiates_version() {
        let _shell = fake_shell();
        let mut specs = vec![retry_spec(0)];
        let mut tray = retry_fixture(&mut specs);
        tray.sync_selection();
        tray.sync_selection();
        SHELL_CALLS.with(|calls| calls.borrow_mut().clear());
        tray.readd_all();
        assert!(!tray.slots[0].shell_installed);
        assert!(!tray.slots[0].version_four);
        tray.sync_selection();
        assert!(tray.slots[0].shell_installed);
        assert!(tray.slots[0].version_four);
        SHELL_CALLS.with(|calls| assert_eq!(calls.borrow().iter().filter(|call| **call == (NIM_SETVERSION, 1)).count(), 1));
    }

    #[test]
    fn persistently_refused_shell_add_has_a_bounded_retry_budget() {
        let _shell = fake_shell();
        SHELL_ADAPTER.with(|adapter| adapter.set(Some(|action, data| {
            SHELL_CALLS.with(|calls| calls.borrow_mut().push((action, data.uID)));
            0
        })));
        let mut specs = vec![retry_spec(0)];
        let mut tray = retry_fixture(&mut specs);
        for _ in 0..30 { tray.sync_selection(); }
        assert!(!tray.slots[0].shell_installed);
        assert_eq!(SHELL_CALLS.with(|calls| calls.borrow().iter().filter(|call| **call == (NIM_ADD, 1)).count()), MAX_ADD_ATTEMPTS as usize);
        tray.readd_all();
        assert_eq!(tray.slots[0].add_attempts, 1,
            "Explorer recovery must reset an exhausted budget and attempt installation again");
        assert_eq!(SHELL_CALLS.with(|calls| calls.borrow().iter().filter(|call| **call == (NIM_ADD, 1)).count()), MAX_ADD_ATTEMPTS as usize + 1);
        specs.clear();
        tray.sync_selection();
        tray.sync_selection();
        assert!(tray.is_empty());
        assert!(!SHELL_CALLS.with(|calls| calls.borrow().iter().any(|call| call.0 == NIM_DELETE)),
            "an allocated HICON does not mean the shell installed it");
    }

    #[test]
    fn topology_change_updates_a_survivors_badge() {
        let _shell = fake_shell();
        let mut specs = vec![retry_spec(0)];
        let mut tray = retry_fixture(&mut specs);
        tray.sync_selection();
        tray.sync_selection();
        specs[0].1.badges = true;
        specs[0].1.index = 2;
        specs.push(retry_spec(1));
        tray.sync_selection();
        assert_eq!(tray.slots[0].badge, Some(2));
    }

    #[test]
    fn tray_click_closes_the_same_flyout_even_after_shell_deactivation() {
        use crate::win::flyout::{Content, Item, State};
        use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageW, SetCursorPos};
        let callbacks = Callbacks {
            user: std::ptr::null_mut(), selection: None, feedback_context: None,
            tooltip: |_, _| String::new(), activate: |_, _, _| {}, settings: |_| {}, exit: |_| {},
            flyout: |_, _| Content { title: "Profiles".into(), items: vec![Item {
                id: "day".into(), name: "Day".into(), icon: "day".into(), state: State::Current }] },
            choose: |_, _, _| {}, glyph: |_, _| None, failure: |_| None,
            settings_snapshot: |_| crate::win::settings::Snapshot { left_click: crate::config::settings::LeftClick::Flyout,
                always_show_monitor_name: false, monitors: 1, profiles: 1, start_at_logon: false },
            settings_apply: |_, _| false, startup_apply: |_, _| false,
        };
        let mut tray = Tray { flyout_generation: 0, window: std::ptr::null_mut(),
            slots: vec![Slot { shell_installed: false, add_attempts: 0, identity: icon_identity("fixture"), uid: 1, monitor: 0,
                glyph: Glyph::Day, badge: None, icon: 0, size: 16, version_four: true }],
            callbacks, taskbar_created: 0, installed: false, monitors: vec!["fixture".into()], settings: None, flyout: None };
        // First prove the ordinary already-open case through the production opener.
        tray.open_flyout(0);
        assert!(tray.flyout.as_ref().unwrap().is_open());
        let shown = tray.flyout.as_ref().unwrap().window_id();
        tray.open_flyout(0);
        assert_eq!(tray.flyout.as_ref().unwrap().window_id(), shown, "programmatic OPEN must be idempotent");
        tray.dispatch(NIN_SELECT, 1);
        assert!(tray.flyout.is_none(), "same tray icon must toggle closed, not replace the popup");
        // Explorer activates before delivering NIN_SELECT. This must still be one close gesture.
        let mut cursor = POINT { x: 0, y: 0 };
        unsafe { GetCursorPos(&mut cursor); }
        let anchor = RECT { left: cursor.x, top: cursor.y, right: cursor.x + 20, bottom: cursor.y + 20 };
        tray.flyout = crate::win::flyout::Flyout::open(std::ptr::null_mut(), Some(anchor),
            (tray.callbacks.flyout)(tray.callbacks.user, 0), 0, tray.callbacks.user, tray.callbacks.choose);
        let window = tray.flyout.as_ref().unwrap().window_id() as HWND;
        unsafe { SetCursorPos(cursor.x, cursor.y); SendMessageW(window, 0x0006, 0, 0); }
        assert_eq!(unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(window) }, 0,
            "anchor deactivation must hide before the shell callback");
        tray.refresh_flyout(); // Publications between deactivation and shell callback must not lose the gesture.
        tray.dispatch(NIN_SELECT, 1);
        assert!(tray.flyout.is_none(), "deactivation before shell callback must not reopen the flyout");
        assert_eq!(unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(window) }, 0,
            "consuming the close gesture must release the hidden HWND");
        tray.dispatch(NIN_SELECT, 1);
        assert!(tray.flyout.as_ref().unwrap().is_open(), "the following click must open normally");
        // Reproduce the actual rapid double-click sequence, not just a lone mocked OPEN.
        // Every release toggles exactly once, including Explorer's DBLCLK second press.
        for click in 0..40 {
            let was_open = tray.flyout.as_ref().is_some_and(|flyout| flyout.is_open());
            tray.dispatch(if click % 2 == 0 { 0x0201 } else { WM_LBUTTONDBLCLK }, 1);
            assert_eq!(tray.flyout.is_some(), was_open, "press cannot toggle");
            tray.dispatch(WM_LBUTTONUP, 1);
            assert_eq!(tray.flyout.is_some(), was_open, "v4 raw UP cannot toggle");
            tray.refresh_flyout();
            tray.dispatch(NIN_SELECT, 1);
            assert_eq!(tray.flyout.is_some(), !was_open, "release {click} must toggle once");
        }
    }

    #[test]
    fn publication_retires_empty_selection_and_queued_shell_callbacks() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PeekMessageW, HWND_MESSAGE, PM_REMOVE, WM_TIMER};
        let busy = std::cell::Cell::new(true);
        let callbacks = Callbacks {
            user: (&busy as *const std::cell::Cell<bool>).cast_mut().cast(),
            selection: Some(|user| if unsafe { &*(user as *const std::cell::Cell<bool>) }.get() { None } else { Some(Vec::new()) }), feedback_context: None,
            tooltip: |_, _| String::new(), activate: |_, _, _| panic!("retired shell event dispatched"),
            settings: |_| {}, exit: |_| {}, flyout: |_, _| panic!("retired OPEN dispatched"),
            choose: |_, _, _| {}, glyph: |_, _| None, failure: |_| None,
            settings_snapshot: |_| crate::win::settings::Snapshot { left_click: crate::config::settings::LeftClick::Cycle,
                always_show_monitor_name: false, monitors: 0, profiles: 0, start_at_logon: false },
            settings_apply: |_, _| false, startup_apply: |_, _| false,
        };
        let mut tray = Tray { flyout_generation: 0, window: std::ptr::null_mut(), slots: vec![Slot { shell_installed: false, add_attempts: 0, identity: icon_identity("mon-a"),
            uid: 1, monitor: 0, glyph: Glyph::Monitor, badge: None, icon: 0, size: 16, version_four: true }],
            callbacks, taskbar_created: 0, installed: false, monitors: vec!["mon-a".into()], settings: None, flyout: None };
        let class = to_wide("STATIC");
        tray.window = unsafe { CreateWindowExW(0, class.as_ptr(), class.as_ptr(), 0, 0, 0, 0, 0, HWND_MESSAGE, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null()) };
        assert!(!tray.window.is_null());
        unsafe { SetWindowLongPtrW(tray.window, GWLP_USERDATA, &mut tray as *mut Tray as isize); }
        tray.publish_state();
        assert_eq!(tray.len(), 1, "busy publication preserves cached slots without waiting");
        busy.set(false);
        std::thread::sleep(std::time::Duration::from_millis(100));
        let mut message = unsafe { std::mem::zeroed() };
        assert_ne!(unsafe { PeekMessageW(&mut message, tray.window, WM_TIMER, WM_TIMER, PM_REMOVE) }, 0,
            "a publication observed before coordinator unlock must schedule a nonblocking retry");
        unsafe { tray_proc(tray.window, message.message, message.wParam, message.lParam); }
        assert!(tray.is_empty(), "empty selection must retire the installed slots");
        tray.dispatch(NIN_SELECT, 1);
        tray.open_flyout(0);
    }

    #[test]
    fn production_flyout_feedback_keeps_failed_and_unverified_outcomes_distinct() {
        use crate::win::flyout::{Content, Item, State, Flyout};
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetDlgItem, GetWindowTextW, SendMessageW};
        fn content(_: *mut c_void, _: usize) -> Content {
            Content { title: "Fixture profiles".into(), items: vec![Item { id: "warm".into(), name: "Warm".into(), icon: "day".into(), state: State::Current }] }
        }
        let callbacks = Callbacks {
            user: std::ptr::null_mut(), selection: None, feedback_context: None, tooltip: |_, _| String::new(), activate: |_, _, _| {}, settings: |_| {}, exit: |_| {}, flyout: content, choose: |_, _, _| {}, glyph: |_, _| None, failure: |_| Some("driver refused the write".into()),
            settings_snapshot: |_| crate::win::settings::Snapshot { left_click: crate::config::settings::LeftClick::Cycle, always_show_monitor_name: false, monitors: 1, profiles: 1, start_at_logon: false }, settings_apply: |_, _| true, startup_apply: |_, _| false,
        };
        let flyout = Flyout::open(std::ptr::null_mut(), None, content(std::ptr::null_mut(), 0), 0, callbacks.user, callbacks.choose).expect("fixture flyout");
        let window = flyout.window_id() as HWND;
        let mut tray = Tray { flyout_generation: 0, window: std::ptr::null_mut(), slots: Vec::new(), taskbar_created: 0, installed: false, monitors: Vec::new(), settings: None, flyout: Some(flyout), callbacks };
        let status = || unsafe {
            let mut text = [0u16; 256];
            let length = GetWindowTextW(GetDlgItem(window, 3), text.as_mut_ptr(), text.len() as i32);
            String::from_utf16_lossy(&text[..length as usize])
        };
        // Exercise the real host message route, including packed row/outcome decoding.
        let class = to_wide("STATIC");
        tray.window = unsafe { CreateWindowExW(0, class.as_ptr(), class.as_ptr(), 0, 0, 0, 0, 0,
            windows_sys::Win32::UI::WindowsAndMessaging::HWND_MESSAGE,
            std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null()) };
        assert!(!tray.window.is_null());
        unsafe {
            SetWindowLongPtrW(tray.window, GWLP_USERDATA, &mut tray as *mut Tray as isize);
            tray_proc(tray.window, OPERATION_RESULT, 99, ((1usize << 2) | 1) as isize);
        }
        assert!(!status().contains("refused"), "late result must not modify a replacement flyout");
        tray.flyout_pending(usize::MAX);
        assert!(status().contains("Applying"), "cycle must report pending without a selected row");
        unsafe {
            let mut item: windows_sys::Win32::UI::Controls::LVITEMW = std::mem::zeroed();
            item.mask = windows_sys::Win32::UI::Controls::LVIF_IMAGE;
            item.iItem = 0;
            assert_ne!(SendMessageW(GetDlgItem(window, 2), 0x104B, 0, &mut item as *mut _ as isize), 0);
            assert_eq!(item.iImage, -2, "cycle pending must clear the native Current marker");
        }
        tray.flyout_result(usize::MAX, 1);
        assert!(status().contains("driver refused"), "cycle failure must not disappear without a row");
        tray.flyout_pending(0);
        assert!(status().contains("Applying"));
        tray.flyout_result(0, 1);
        assert!(status().contains("driver refused"), "publication must not erase failure feedback: {}", status());
        tray.flyout_result(0, 3);
        assert!(status().contains("unverified"));
        assert!(!status().contains("refused"));
    }

    #[test]
    fn profile_reload_closes_a_flyout_with_stale_row_identities() {
        use crate::win::flyout::{Content, Item, State, Flyout};
        fn content(user: *mut c_void, _: usize) -> Content {
            let replaced = unsafe { *(user as *const bool) };
            Content { title: "Profiles".into(), items: vec![Item {
                id: if replaced { "night" } else { "day" }.into(),
                name: if replaced { "Night" } else { "Day" }.into(),
                icon: "day".into(), state: State::Normal,
            }] }
        }
        let mut replaced = false;
        let user = (&mut replaced as *mut bool).cast();
        let callbacks = Callbacks {
            user, selection: None, feedback_context: None, tooltip: |_, _| String::new(), activate: |_, _, _| {}, settings: |_| {},
            exit: |_| {}, flyout: content, choose: |_, _, _| {}, glyph: |_, _| None,
            failure: |_| None, settings_snapshot: |_| crate::win::settings::Snapshot {
                left_click: crate::config::settings::LeftClick::Cycle,
                always_show_monitor_name: false, monitors: 1, profiles: 1, start_at_logon: false,
            }, settings_apply: |_, _| true, startup_apply: |_, _| false,
        };
        let popup = Flyout::open(std::ptr::null_mut(), None, content(user, 0), 0, user,
            callbacks.choose).expect("native popup");
        let window = popup.window_id() as HWND;
        let mut tray = Tray { flyout_generation: 0, window: std::ptr::null_mut(), slots: Vec::new(), callbacks,
            taskbar_created: 0, installed: false, monitors: Vec::new(), settings: None,
            flyout: Some(popup) };
        replaced = true;
        assert!(replaced);
        tray.refresh_flyout();
        assert!(tray.flyout.is_none(), "stale profile rows must no longer be actionable");
        assert_eq!(unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(window) }, 0);
    }

    #[test]
    fn production_settings_open_installs_startup_callback_and_restores_effective_state() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetDlgItem, GetWindowTextW, SendMessageW};
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
        struct Context { effective: bool, refuse: bool, calls: usize }
        fn snapshot(user: *mut c_void) -> crate::win::settings::Snapshot {
            let context = unsafe { &*(user as *const Context) };
            crate::win::settings::Snapshot { left_click: crate::config::settings::LeftClick::Cycle, always_show_monitor_name: false, monitors: 1, profiles: 2, start_at_logon: context.effective }
        }
        fn apply(user: *mut c_void, enabled: bool) -> bool {
            let context = unsafe { &mut *(user as *mut Context) };
            context.calls += 1;
            if context.refuse { return false; }
            context.effective = enabled;
            true
        }
        let mut context = Context { effective: false, refuse: false, calls: 0 };
        let mut tray = Tray { flyout_generation: 0,
            window: std::ptr::null_mut(), slots: Vec::new(), taskbar_created: 0, installed: false, monitors: Vec::new(), settings: None, flyout: None,
            callbacks: Callbacks {
                user: (&mut context as *mut Context).cast(), selection: None, feedback_context: None, tooltip: |_, _| String::new(), activate: |_, _, _| {}, settings: |_| {}, exit: |_| {}, flyout: |_, _| panic!("unused"), choose: |_, _, _| {}, glyph: |_, _| None, failure: |_| None,
                settings_snapshot: snapshot, settings_apply: |_, _| true, startup_apply: apply,
            },
        };
        // Exercise the actual production opener, not a dialog fixture that installs its own handler.
        tray.open_settings();
        let window = tray.settings.as_ref().expect("production settings dialog").window_id() as HWND;
        unsafe {
            let checkbox = GetDlgItem(window, crate::win::settings::STARTUP_BOX);
            assert_ne!(IsWindowEnabled(checkbox), 0, "production opener must enable startup editing");
            SendMessageW(checkbox, 0x00F1, 1, 0);
            SendMessageW(window, 0x0111, crate::win::settings::STARTUP_BOX as usize, 0);
            assert_eq!(context.calls, 1, "callback must receive the tray user context");
            assert!(context.effective);
            assert_eq!(SendMessageW(checkbox, 0x00F0, 0, 0), 1);
            context.refuse = true;
            SendMessageW(checkbox, 0x00F1, 0, 0);
            SendMessageW(window, 0x0111, crate::win::settings::STARTUP_BOX as usize, 0);
            assert_eq!(context.calls, 2);
            assert_eq!(SendMessageW(checkbox, 0x00F0, 0, 0), 1, "failure must restore read-back state");
            let mut text = [0u16; 256];
            let length = GetWindowTextW(GetDlgItem(window, 107), text.as_mut_ptr(), text.len() as i32);
            assert!(String::from_utf16_lossy(&text[..length as usize]).contains("not saved"));
        }
    }

    #[test]
    fn an_icon_identity_is_stable_per_monitor_and_differs_between_monitors() {
        let first = icon_identity("mon-227062c49310910f");
        assert_eq!(first, icon_identity("mon-227062c49310910f"));
        assert_ne!(first, icon_identity("mon-other"));
        // A restarted process must derive the same identity, so nothing here may be random.
        assert_eq!(icon_identity("mon-227062c49310910f"), first);
        assert_eq!(first[6] & 0xF0, 0x50);
    }

    #[test]
    fn a_tooltip_carries_the_index_and_the_state_but_no_percentage() {
        assert_eq!(
            tooltip(2, 3, "MSI MAG275R", true, "Night"),
            "2/3 MSI MAG275R - Night"
        );
        // With one monitor the index is redundant; the name follows the preference.
        assert_eq!(
            tooltip(1, 1, "MSI MAG275R", true, "Custom"),
            "MSI MAG275R - Custom"
        );
        assert_eq!(tooltip(1, 1, "MSI MAG275R", false, "Custom"), "Custom");
        assert!(tooltip(1, 1, "MSI MAG275R", true, "Custom").chars().count() <= 120);
    }

    #[test]
    fn the_monitor_name_is_omitted_only_for_one_monitor_and_only_when_asked() {
        // One monitor, preference off: no name at all.
        assert_eq!(monitor_label(1, 1, "MSI MAG275R", false), "");
        // One monitor, preference on: the name.
        assert_eq!(monitor_label(1, 1, "MSI MAG275R", true), "MSI MAG275R");
        // Several monitors: index and name regardless of the preference.
        assert_eq!(monitor_label(2, 2, "MSI MAG275R", false), "2/2 MSI MAG275R");
        assert_eq!(monitor_label(2, 2, "MSI MAG275R", true), "2/2 MSI MAG275R");
        // With the name omitted the tooltip starts at the state, with no leading separator.
        // The tooltip names the profile and nothing else: a brightness percentage here was a claim
        // about the hardware that a stale cache could get wrong.
        assert_eq!(tooltip(1, 1, "MSI MAG275R", false, "Night"), "Night");
        assert_eq!(tooltip(1, 1, "MSI MAG275R", true, "Night"), "MSI MAG275R - Night");
    }

    #[test]
    fn a_long_tooltip_is_truncated_without_splitting_a_character() {
        let name = "М".repeat(200);
        let text = tooltip(1, 1, &name, true, "Night");
        assert!(text.chars().count() <= 120, "{}", text.chars().count());
        assert!(text.ends_with('…'));
    }

    /// Every built-in glyph name, for tests that must cover the whole set.
    const ALL_GLYPHS: [Glyph; 15] = [
        Glyph::Monitor,
        Glyph::Custom,
        Glyph::Day,
        Glyph::Night,
        Glyph::Dawn,
        Glyph::Dusk,
        Glyph::Coding,
        Glyph::Reading,
        Glyph::Movie,
        Glyph::Gaming,
        Glyph::Work,
        Glyph::Presentation,
        Glyph::Photo,
        Glyph::Eco,
        Glyph::Focus,
    ];

    #[test]
    fn every_glyph_is_drawn_in_colour_with_content_at_real_tray_sizes() {
        // The owner rejected the monochrome set; this is the assertion that replaces the old one.
        for glyph in ALL_GLYPHS {
            for size in [16u32, 20, 24, 32, 48] {
                let icon = render(glyph, None, size);
                assert_eq!(icon.width, size);
                assert_eq!(icon.pixels.len(), (size * size * 4) as usize);
                assert!(icon.painted() > 10, "{glyph:?} at {size} painted nothing");
                assert!(icon.has_colour(), "{glyph:?} at {size} was drawn in grey");
            }
        }
    }

    #[test]
    fn a_glyph_edge_carries_partial_alpha_instead_of_a_staircase() {
        // Supersampling is what makes a 16 px icon look drawn; a hard mask has only 0 and 255.
        for glyph in [Glyph::Day, Glyph::Night, Glyph::Focus] {
            let icon = render(glyph, None, 16);
            assert!(
                icon.partial_alpha() > 4,
                "{glyph:?} had {} antialiased pixels",
                icon.partial_alpha()
            );
            // No pixel is fully opaque outside the alpha range, and transparent pixels stay colourless.
            for pixel in icon.pixels.chunks(4) {
                if pixel[3] == 0 {
                    assert_eq!(&pixel[..3], &[0, 0, 0]);
                }
            }
        }
    }

    #[test]
    fn the_glyphs_have_distinct_silhouettes_and_distinct_colours() {
        // Colour alone cannot carry the meaning: the notification area may render at 16 px, in High
        // Contrast, or on a coloured taskbar. Two names must differ in shape as well as in hue.
        for (index, left) in ALL_GLYPHS.iter().enumerate() {
            for right in ALL_GLYPHS.iter().skip(index + 1) {
                let a = render(*left, None, 32);
                let b = render(*right, None, 32);
                assert_ne!(a.pixels, b.pixels, "{left:?} and {right:?} look identical");
                assert_ne!(
                    palette(*left),
                    palette(*right),
                    "{left:?} and {right:?} share a colour"
                );
            }
        }
    }

    #[test]
    fn a_sun_and_a_crescent_fill_enough_of_a_sixteen_pixel_icon() {
        // The notification area draws a 16 px icon at 16 px, so artwork that covers a third of the
        // square reads as a speck. This is the measurement that keeps the shapes honest.
        for glyph in [Glyph::Day, Glyph::Night] {
            let bitmap = render(glyph, None, 16);
            let painted = bitmap.painted();
            assert!(
                painted * 100 / (16 * 16) >= 30,
                "{glyph:?} covers {painted} of 256 pixels"
            );
        }
        // A badge costs room but must not erase the glyph.
        let badged = render(Glyph::Day, Some(2), 16);
        assert!(badged.painted() * 100 / (16 * 16) >= 15);
    }

    #[test]
    fn a_badge_changes_the_icon_and_supports_two_digits() {
        let plain = render(Glyph::Night, None, 32);
        let badged = render(Glyph::Night, Some(1), 32);
        assert_ne!(plain.pixels, badged.pixels);
        let tenth = render(Glyph::Night, Some(10), 32);
        assert_ne!(badged.pixels, tenth.pixels, "10 must not look like 1");
        // The badge is opaque and touches the bottom-right corner.
        let corner = ((31 * 32 + 31) * 4) as usize;
        assert_eq!(tenth.pixels[corner + 3], 255);
    }

    #[test]
    fn the_badge_digits_are_readable_on_an_opaque_plate() {
        // White on the dark plate, well above the WCAG 4.5:1 minimum for small text, so the numeral
        // survives at 16 px without relying on the glyph's own colour.
        assert!(
            contrast_ratio(BADGE_TEXT, BADGE_PLATE) >= 4.5,
            "contrast was {}",
            contrast_ratio(BADGE_TEXT, BADGE_PLATE)
        );
        // The plate is a solid block: every pixel of the bottom-right corner is opaque.
        let icon = render(Glyph::Day, Some(2), 16);
        let corner = ((15 * 16 + 15) * 4) as usize;
        assert_eq!(icon.pixels[corner + 3], 255);
        // And the digits are painted on it: the badge area contains both plate and text colours.
        let mut plate = 0usize;
        let mut text = 0usize;
        for y in 10..16 {
            for x in 10..16 {
                if let Some(pixel) = icon.pixel(x, y) {
                    if pixel.3 == 255 && (pixel.0, pixel.1, pixel.2) == BADGE_PLATE {
                        plate += 1;
                    }
                    if pixel.3 == 255 && (pixel.0, pixel.1, pixel.2) == BADGE_TEXT {
                        text += 1;
                    }
                }
            }
        }
        assert!(plate > 8, "plate pixels: {plate}");
        assert!(text > 3, "digit pixels: {text}");
    }

    #[test]
    fn the_menu_is_settings_then_exit_with_nothing_else() {
        let items = menu_items();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].1, "Settings");
        assert_eq!(items[1].1, "Exit");
        assert_ne!(items[0].0, items[1].0);
        // The regression: a separator is not a command and must not be inserted by position.
        assert!(items.iter().all(|(_, label)| !label.is_empty()));
    }

    // -----------------------------------------------------------------------
    // Callback decoding: one encoding per icon, chosen by that icon's own negotiation
    // -----------------------------------------------------------------------

    /// `LOWORD(event) | HIWORD(icon id)`, the version-4 packing.
    fn packed(uid: u32, event: u32) -> isize {
        (((uid as u32) << 16) | (event & 0xFFFF)) as isize
    }

    #[test]
    fn a_version_four_icon_is_decoded_from_the_packed_lparam() {
        let slots = [(1u32, true), (2u32, true)];
        // NIN_SELECT on icon 2: the id travels in HIWORD, the event in LOWORD.
        assert_eq!(decode_callback(&slots, 0, packed(2, NIN_SELECT)), Some((2, NIN_SELECT)));
        assert_eq!(
            decode_callback(&slots, 0, packed(1, WM_CONTEXTMENU)),
            Some((1, WM_CONTEXTMENU))
        );
    }

    #[test]
    fn a_legacy_icon_is_decoded_from_wparam_and_lparam() {
        let slots = [(1u32, false)];
        // Legacy: wParam carries the id, lParam is the raw message.
        assert_eq!(
            decode_callback(&slots, 1, WM_LBUTTONUP as isize),
            Some((1, WM_LBUTTONUP))
        );
        // A legacy click whose lParam happens to have a non-zero high word is still legacy, because
        // the icon that owns this id never accepted version 4.
        assert_eq!(
            decode_callback(&slots, 1, packed(9, NIN_SELECT)),
            Some((1, packed(9, NIN_SELECT) as u32))
        );
    }

    #[test]
    fn a_mixed_set_routes_each_icon_by_its_own_negotiation() {
        // Icon 1 accepted version 4, icon 2 did not. One global flag cannot decode this set: with the
        // flag false, the packed message for icon 1 would be read as a legacy click on icon 0.
        let slots = [(1u32, true), (2u32, false)];
        assert_eq!(
            decode_callback(&slots, 0, packed(1, NIN_KEYSELECT)),
            Some((1, NIN_KEYSELECT))
        );
        assert_eq!(
            decode_callback(&slots, 2, WM_LBUTTONUP as isize),
            Some((2, WM_LBUTTONUP))
        );
        // No icon owns this message, so nothing is activated.
        assert_eq!(decode_callback(&slots, 7, WM_LBUTTONUP as isize), None);
    }

    #[test]
    fn rapid_click_sequences_activate_once_per_release_not_per_double_click_notification() {
        // Explorer's second press is DBLCLK rather than DOWN, but it still has UP + SELECT.
        // Do not debounce by time: every completed rapid click must be delivered.
        for version_four in [false, true] {
            for clicks in 1..=100 {
                let mut events = Vec::new();
                for click in 0..clicks {
                    events.push(if click % 2 == 0 { 0x0201 } else { WM_LBUTTONDBLCLK });
                    events.push(WM_LBUTTONUP);
                    if version_four { events.push(NIN_SELECT); }
                }
                let count = events.into_iter().filter_map(|event| activation_for(event, version_four)).count();
                assert_eq!(count, clicks, "{clicks} rapid clicks, v4={version_four}");
            }
        }
    }

    #[test]
    fn one_physical_click_starts_exactly_one_activation() {
        // Observed on this machine with a version-4 icon: one left click delivers all three of these.
        // Reacting to each one opened the flyout three times and would have applied a profile three
        // times, which is a hardware write nobody asked for.
        let events = [0x0201, WM_LBUTTONUP, NIN_SELECT];
        let activations: Vec<Activation> = events
            .iter()
            .filter_map(|event| activation_for(*event, true))
            .collect();
        assert_eq!(activations, vec![Activation::Primary]);
        // A legacy icon never receives NIN_SELECT, so its button-up is the activation.
        let legacy: Vec<Activation> = events
            .iter()
            .filter_map(|event| activation_for(*event, false))
            .collect();
        assert_eq!(legacy, vec![Activation::Primary]);
        assert_eq!(
            activation_for(WM_LBUTTONDBLCLK, true),
            None
        );
    }

    #[test]
    fn the_context_menu_opens_once_per_click() {
        // Version 4 reports a right click as WM_CONTEXTMENU; the legacy pair also arrives with it.
        assert!(opens_menu(WM_CONTEXTMENU, true));
        assert!(!opens_menu(WM_RBUTTONUP, true));
        assert!(opens_menu(WM_RBUTTONUP, false));
        assert!(opens_menu(WM_CONTEXTMENU, false));
        assert!(!opens_menu(NIN_SELECT, true));
    }

    #[test]
    fn a_glyph_name_falls_back_to_the_neutral_monitor() {
        assert_eq!(Glyph::from_name("night"), Glyph::Night);
        assert_eq!(Glyph::from_name("day"), Glyph::Day);
        assert_eq!(Glyph::from_name("nonsense"), Glyph::Monitor);
    }

    #[test]
    fn the_tooltip_field_is_nul_terminated_and_truncated() {
        let mut field = vec![0xFFFFu16; 8];
        fill(&mut field, "abcdef");
        assert_eq!(&field[..7], &[97, 98, 99, 100, 101, 102, 0]);
        let mut small = vec![0u16; 4];
        fill(&mut small, "abcdefgh");
        assert_eq!(small[3], 0);
    }
}
