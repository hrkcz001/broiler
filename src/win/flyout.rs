//! The modeless profile flyout.
//!
//! A compact popup anchored to one tray icon. Its rows are a standard themed list view driven by an
//! image list, not a hand-drawn button per profile: that is what gives selection, hover, keyboard
//! navigation, a visible focus rectangle and the screen-reader behaviour of a real control.
//!
//! Two cues are kept apart on purpose. Which profile the monitor is *in* is a trailing annotation,
//! while the row the user is pointing at or has moved to with the arrow keys is the list view's own
//! selection and focus. Native state metadata stays available in a zero-width column. Marking the current profile by selecting
//! its row would make "what is true" and "what is focused" the same thing, and they are not.
//!
//! Pending and failed operations get a short status line at the bottom instead of being appended to
//! profile names, so a name never changes because an operation is running.
//!
//! There is deliberately no Settings control here: this surface picks a profile, and every other
//! action lives in the settings window or on the command line.

use std::ffi::c_void;

use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateDIBSection, DeleteObject, GetMonitorInfoW, MonitorFromPoint,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::UI:: Controls::{
    ImageList_Add, ImageList_Create, ImageList_Destroy, InitCommonControlsEx, ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX,
    LVCOLUMNW, LVITEMW, NMHDR, NMITEMACTIVATE, NMLVKEYDOWN,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetCursorPos, GetSystemMetrics,
    GetWindowLongPtrW, IsWindow, LoadCursorW, RegisterClassExW, SendMessageW, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, CREATESTRUCTW, CS_DROPSHADOW, CS_HREDRAW,
    CS_VREDRAW, GWLP_USERDATA, IDC_ARROW, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE, SWP_NOZORDER,
    SW_SHOW, WNDCLASSEXW, WS_CHILD, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    WS_TABSTOP, WS_VISIBLE,
};

use crate::win::wide::to_wide;
use crate::win::theme;

/// Controls the flyout creates.
const TITLE_ID: i32 = 1;
const LIST_ID: i32 = 2;
const STATUS_ID: i32 = 3;

/// `WC_LISTVIEW`.
const LISTVIEW_CLASS: &str = "SysListView32";

/// The private message range, spelled out because not every `windows-sys` version exports `WM_APP`.
const WM_APP: u32 = 0x8000;

/// Owner to tray: open a flyout for the monitor in `wParam`.
pub const OPEN: u32 = WM_APP + 40;

/// Apply result: row in `wParam`; `lParam` 0 verified, 1 failed, 2 pending, 3 unverified.
pub const RESULT: u32 = WM_APP + 41;

// List view messages, from `commctrl.h`.
const LVM_SETIMAGELIST: u32 = 0x1003;
const LVM_SETITEMSTATE: u32 = 0x102B;
const LVM_SETEXTENDEDLISTVIEWSTYLE: u32 = 0x1036;
const LVM_GETNEXTITEM: u32 = 0x100C;
const LVM_SETITEMW: u32 = 0x104C;
const LVM_INSERTITEMW: u32 = 0x104D;
const LVM_INSERTCOLUMNW: u32 = 0x1061;
const LVIF_TEXT: u32 = 0x0001;
const LVIF_IMAGE: u32 = 0x0002;
const LVIF_PARAM: u32 = 0x0004;
const LVIF_STATE: u32 = 0x0008;
const LVIS_FOCUSED: u32 = 0x0001;
const LVS_REPORT: u32 = 0x0001;
const LVS_SINGLESEL: u32 = 0x0004;
const LVS_SHOWSELALWAYS: u32 = 0x0008;
const LVS_NOCOLUMNHEADER: u32 = 0x4000;
/// The list view must not destroy an image list owned by `Flyout` when the control closes.
const LVS_SHAREIMAGELISTS: u32 = 0x0040;
const LVS_EX_FULLROWSELECT: u32 = 0x0000_0020;
const LVS_EX_SUBITEMIMAGES: u32 = 0x0000_0002;
const LVS_EX_DOUBLEBUFFER: u32 = 0x0001_0000;
const LVNI_FOCUSED: u32 = 0x0001;
const LVSIL_SMALL: usize = 1;
/// `LVN_FIRST - 55`: the list view's key-down notification.
const LVN_KEYDOWN: i32 = -155;
/// `NM_CLICK`, as it arrives in `NMHDR.code`.
const NM_CLICK: i32 = -2;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_CTLCOLORSTATIC: u32 = 0x0138;
const WM_CTLCOLORLISTBOX: u32 = 0x0134;
const LVM_SETBKCOLOR: u32 = 0x1001;
const LVM_SETTEXTCOLOR: u32 = 0x1024;
const LVM_SETTEXTBKCOLOR: u32 = 0x1026;
const VK_RETURN: usize = 0x0D;
const VK_ESCAPE: usize = 0x1B;

/// The state one row can be in. `Pending` and `Failed` describe an operation, not a profile, so they
/// are shown in the status line instead of in the row caption.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// The profile this monitor is verified to be in.
    Current,
    /// Writes were acknowledged, but readback did not confirm the requested profile.
    Unverified,
    /// Nothing known about this profile and this monitor.
    Normal,
    /// A request is in flight.
    Pending,
    /// The request failed; the reason is shown as given.
    Failed(String),
}

/// One row.
#[derive(Clone, Debug)]
pub struct Item {
    pub id: String,
    pub name: String,
    /// The profile's icon name, drawn in the row.
    pub icon: String,
    pub state: State,
}

/// What the owner hands over when it opens the flyout.
#[derive(Clone, Debug)]
pub struct Content {
    pub title: String,
    pub items: Vec<Item>,
}

/// The header of the flyout.
///
/// Several controlled monitors are always identified by index and name, because the popup belongs to
/// one icon and the user has to be able to tell which. A single monitor uses its name only when
/// `tray.always_show_monitor_name` is on; otherwise the heading is the neutral `Profiles`, which is
/// what "omit the monitor name" means for a window that still needs a title.
pub fn heading(index: usize, total: usize, name: &str, show_name: bool) -> String {
    if total > 1 {
        return format!("Monitor {index} \u{2014} {name}");
    }
    if show_name {
        return name.to_string();
    }
    String::from("Profiles")
}

/// The caption of one row: the profile's own name, never decorated with operation state.
pub fn item_text(name: &str, _state: &State) -> String {
    name.to_string()
}

/// The text of the leading state column: the accessible name of the current marker.
pub fn marker_text(state: &State) -> &'static str {
    match state {
        State::Current => "Current",
        State::Unverified => "Unverified",
        _ => "",
    }
}

/// The short status line under the rows. Empty means "nothing to report".
pub fn status_text(state: &State, name: &str) -> String {
    match state {
        State::Normal | State::Current => String::new(),
        State::Pending => format!("Applying {name}\u{2026}"),
        State::Unverified => format!("{name}: writes acknowledged, but readback did not match (unverified)"),
        State::Failed(reason) => format!("{name}: {reason}"),
    }
}

/// Where the popup goes for an anchor rectangle, kept inside the work area.
///
/// Preference is below the icon and left-aligned with it, which is where the shell puts its own
/// flyouts. Above is used when there is no room below, and the result is clamped last, so an icon in
/// the bottom-right corner of a display with a taskbar still yields an entirely visible popup.
/// Negative desktop coordinates need no special case: the arithmetic is signed throughout.
pub fn place(anchor: RECT, width: i32, height: i32, work: RECT) -> (i32, i32) {
    place_with_gap(anchor, width, height, work, 12)
}

fn place_with_gap(anchor: RECT, width: i32, height: i32, work: RECT, gap: i32) -> (i32, i32) {
    let below = anchor.bottom + gap;
    let above = anchor.top - height - gap;
    let y = if below + height <= work.bottom {
        below
    } else if above >= work.top {
        above
    } else {
        below
    };
    let x = clamp(anchor.left, work.left + gap, work.right - width - gap);
    let y = clamp(y, work.top + gap, work.bottom - height - gap);
    (x, y)
}

fn clamp(value: i32, low: i32, high: i32) -> i32 {
    if high < low {
        return low;
    }
    value.max(low).min(high)
}

/// Sizes for one DPI. Everything scales, so the popup stays readable at 200 %.
struct Metrics {
    width: i32,
    margin: i32,
    title_height: i32,
    row_height: i32,
    status_height: i32,
    gap: i32,
    /// Icon and marker size in pixels.
    icon: i32,
    /// Native state metadata is retained for accessibility, without a visible report column.
    state_column: i32,
}

impl Metrics {
    fn new(dpi: u32) -> Metrics {
        let scale = |px: i32| (px * dpi as i32 + 48) / 96;
        Metrics {
            width: scale(340),
            margin: scale(12),
            title_height: scale(24),
            row_height: scale(36),
            status_height: scale(20),
            gap: scale(6),
            icon: scale(32),
            state_column: 0,
        }
    }

    fn list_height(&self, rows: usize) -> i32 {
        (rows.max(1) as i32) * self.row_height + 2
    }

    fn title_top(&self) -> i32 {
        self.margin
    }

    fn list_top(&self) -> i32 {
        self.margin + self.title_height + self.gap
    }

    fn status_top(&self, rows: usize) -> i32 {
        self.list_top() + self.list_height(rows) + self.gap
    }

    fn height(&self, rows: usize) -> i32 {
        self.status_top(rows) + self.status_height + self.margin
    }
}

/// The open popup.
pub struct Flyout {
    window: HWND,
    /// Original shell icon rectangle, not the popup rectangle.
    anchor: Option<RECT>,
    title: HWND,
    list: HWND,
    status: HWND,
    /// The image list: 0 is blank, 1 is the current marker, then one per profile icon.
    images: isize,
    items: Vec<Item>,
    /// Index into the owner's monitor list, echoed back with every choice.
    target: usize,
    user: *mut c_void,
    choose: fn(*mut c_void, usize, usize),
}

impl Drop for Flyout {
    fn drop(&mut self) {
        unsafe {
            if !self.window.is_null() && IsWindow(self.window) != 0 {
                DestroyWindow(self.window);
            }
            self.window = std::ptr::null_mut();
            if self.images != 0 {
                ImageList_Destroy(self.images as isize);
                self.images = 0;
            }
        }
    }
}

/// The current-profile marker is image 0 of the image list; profile icons follow it.
///
/// A row without the marker asks for `I_IMAGENONE` rather than for a blank image: an all-transparent
/// bitmap loses its alpha channel on the way into an image list and arrives as an opaque black square,
/// which is a defect the shell will happily draw.
const IMAGE_CURRENT: i32 = 0;
const IMAGE_NONE: i32 = -2;
const IMAGES_FIXED: usize = 1;

unsafe extern "system" fn flyout_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if message == 0x0081 {
        let create = &*(lparam as *const CREATESTRUCTW);
        SetWindowLongPtrW(window, GWLP_USERDATA, create.lpCreateParams as isize);
        return 1;
    }
    if message == 0x0082 {
        SetWindowLongPtrW(window, GWLP_USERDATA, 0);
        return 0;
    }
    let flyout = GetWindowLongPtrW(window, GWLP_USERDATA) as *mut Flyout;
    let Some(flyout) = flyout.as_ref() else {
        return DefWindowProcW(window, message, wparam, lparam);
    };

    match message {
        0x000F => {
            let mut ps: windows_sys::Win32::Graphics::Gdi::PAINTSTRUCT = std::mem::zeroed();
            let dc = windows_sys::Win32::Graphics::Gdi::BeginPaint(window, &mut ps);
            let mut rect: RECT = std::mem::zeroed();
            GetClientRect(window, &mut rect);
            let brush = theme::brush(dc, theme::BORDER, theme::TEXT);
            windows_sys::Win32::Graphics::Gdi::FrameRect(dc, &rect, brush);
            windows_sys::Win32::Graphics::Gdi::EndPaint(window, &ps);
            0
        }
        WM_ERASEBKGND => {
            let dc = wparam as windows_sys::Win32::Graphics::Gdi::HDC;
            let mut client: RECT = std::mem::zeroed();
            GetClientRect(window, &mut client);
            let brush = theme::colorref(theme::WINDOW);
            let brush = windows_sys::Win32::Graphics::Gdi::CreateSolidBrush(brush);
            if !brush.is_null() {
                windows_sys::Win32::Graphics::Gdi::FillRect(dc, &client, brush);
                windows_sys::Win32::Graphics::Gdi::DeleteObject(brush as *mut c_void);
            }
            1
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORLISTBOX => {
            let dc = wparam as windows_sys::Win32::Graphics::Gdi::HDC;
            theme::surface_brush(dc) as isize
        }
        // Losing the foreground closes the popup: it is one click away, and a popup that stays behind
        // other windows is a stray window. `WM_ACTIVATE` with an inactive, non-minimised state is a
        // click elsewhere, which is the documented dismissal gesture for a tray flyout.
        0x0006 => {
            let activated = (wparam & 0xFFFF) as u32;
            if activated == 0 {
                let mut pointer = POINT { x: 0, y: 0 };
                GetCursorPos(&mut pointer);
                if flyout.anchor.is_some_and(|anchor| pointer.x >= anchor.left && pointer.x < anchor.right
                    && pointer.y >= anchor.top && pointer.y < anchor.bottom) {
                    // Explorer takes the foreground on mouse-down, before NIN_SELECT on release.
                    // Hide immediately but retain this popup until the shell callback consumes the
                    // close gesture. This survives intervening publications, without a timing guess.
                    ShowWindow(window, 0);
                    windows_sys::Win32::UI::WindowsAndMessaging::SetTimer(window, 0x7001, 50, None);
                } else {
                    DestroyWindow(window);
                }
            }
            0
        }
        0x0113 if wparam == 0x7001 => {
            // An aborted tray press has no SELECT callback. Keep the hidden popup only
            // while the physical press is in flight; a queued release callback runs before
            // this low-priority timer, so it can still consume the close gesture.
            if windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(1) >= 0 {
                windows_sys::Win32::UI::WindowsAndMessaging::KillTimer(window, 0x7001);
                DestroyWindow(window);
            }
            0
        }
        0x0111 if wparam as u16 as i32 == super::chrome::CLOSE => {
            DestroyWindow(window);
            0
        }
        0x0100 => {
            // Escape dismisses without applying anything.
            if wparam == VK_ESCAPE {
                DestroyWindow(window);
            }
            0
        }
        0x0010 => {
            DestroyWindow(window);
            0
        }
        // WM_NOTIFY: a click, a double click or Enter on the focused row starts the apply.
        0x004E => {
            let header = &*(lparam as *const NMHDR);
            if header.idFrom as i32 != LIST_ID {
                return 0;
            }
            match header.code as i32 {
                -12 => {
                    // Keep native list semantics and accessible state metadata, but paint the
                    // state as a quiet trailing annotation on an action, not a report column.
                    let draw = &*(lparam as *const windows_sys::Win32::UI::Controls::NMLVCUSTOMDRAW);
                    match draw.nmcd.dwDrawStage {
                        1 => 0x20,
                        0x10001 => {
                            // Native selection state remains accessible, but never asks User32
                            // to paint the system-blue highlight over the themed action row.
                            let draw = &mut *(lparam as *mut windows_sys::Win32::UI::Controls::NMLVCUSTOMDRAW);
                            draw.nmcd.uItemState &= !(0x0001 | 0x0010); // CDIS_SELECTED | CDIS_FOCUS
                            draw.clrText = theme::colorref(theme::TEXT);
                            draw.clrTextBk = theme::colorref(theme::SURFACE);
                            0x10 | 0x0002 // postpaint + CDRF_NEWFONT
                        }
                        0x10002 => {
                            let state = SendMessageW(flyout.list, 0x102C, draw.nmcd.dwItemSpec, 1);
                            if state & 1 != 0 && SendMessageW(flyout.list, 0x0129, 0, 0) & 1 == 0 {
                                let mut focus = draw.nmcd.rc;
                                windows_sys::Win32::Graphics::Gdi::InflateRect(&mut focus, -2, -2);
                                let brush = theme::brush(draw.nmcd.hdc, theme::ACCENT, theme::TEXT);
                                windows_sys::Win32::Graphics::Gdi::FrameRect(draw.nmcd.hdc, &focus, brush);
                            }
                            if let Some(item) = flyout.items.get(draw.nmcd.dwItemSpec) {
                                let label = marker_text(&item.state);
                                if !label.is_empty() {
                                    let dpi = windows_sys::Win32::UI::HiDpi::GetDpiForWindow(window).max(96);
                                    let mut rect = draw.nmcd.rc;
                                    rect.right -= (10 * dpi / 96) as i32;
                                    rect.left = rect.right - (90 * dpi / 96) as i32;
                                    theme::muted_brush(draw.nmcd.hdc);
                                    let text = to_wide(label);
                                    windows_sys::Win32::Graphics::Gdi::DrawTextW(draw.nmcd.hdc,
                                        text.as_ptr(), -1, &mut rect, 0x0002 | 0x0004 | 0x0020 | 0x0800);
                                }
                            }
                            0
                        }
                        _ => 0,
                    }
                }
                NM_CLICK => {
                    SendMessageW(window, 0x0127, 1 | (1 << 16), 0); // mouse hides keyboard focus only
                    let item = &*(lparam as *const NMITEMACTIVATE);
                    activ(flyout, item.iItem);
                    0
                }
                LVN_KEYDOWN => {
                    SendMessageW(window, 0x0127, 2 | (1 << 16), 0);
                    let key = &*(lparam as *const NMLVKEYDOWN);
                    // The list owns keyboard focus, so its Escape notification must dismiss the
                    // popup too; WM_KEYDOWN on the parent alone cannot receive that key.
                    if key.wVKey as usize == VK_ESCAPE {
                        DestroyWindow(window);
                        return 0;
                    }
                    if key.wVKey as usize == VK_RETURN {
                        let focused = SendMessageW(
                            flyout.list,
                            LVM_GETNEXTITEM,
                            usize::MAX, // -1: from the beginning
                            LVNI_FOCUSED as isize,
                        );
                        activ(flyout, focused as i32);
                    }
                    0
                }
                _ => 0,
            }
        }
        _ => DefWindowProcW(window, message, wparam, lparam),
    }
}

/// Report a chosen row to the owner. Out-of-range indices are ignored rather than guessed.
fn activ(flyout: &Flyout, index: i32) {
    if index < 0 || index as usize >= flyout.items.len() {
        return;
    }
    crate::log_info!("flyout row {index} chosen for slot {}", flyout.target);
    (flyout.choose)(flyout.user, flyout.target, index as usize);
}

const FLYOUT_CLASS: &str = "BroilerFlyout";

unsafe fn register_class() {
    let class_name = to_wide(FLYOUT_CLASS);
    let mut class: WNDCLASSEXW = std::mem::zeroed();
    class.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
    // CS_DROPSHADOW is the documented way for a popup to get the shell's shadow instead of a
    // hand-painted one.
    class.style = CS_HREDRAW | CS_VREDRAW | CS_DROPSHADOW;
    class.lpfnWndProc = Some(flyout_proc);
    class.hInstance = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null());
    class.hCursor = LoadCursorW(std::ptr::null_mut(), IDC_ARROW as *const u16);
    // The dialog face, so the heading and the status line sit on the window's own colour.
    class.hbrBackground = (windows_sys::Win32::Graphics::Gdi::COLOR_WINDOW + 1) as usize as *mut c_void;
    class.lpszClassName = class_name.as_ptr();
    let _ = RegisterClassExW(&class);
    // The class name is copied into the registered class, so the local vector may go.
    std::mem::forget(class_name);
}

/// Ask for the list-view class before one is created.
pub fn init_common_controls() {
    unsafe {
        let mut settings: INITCOMMONCONTROLSEX = std::mem::zeroed();
        settings.dwSize = std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32;
        settings.dwICC = ICC_LISTVIEW_CLASSES;
        InitCommonControlsEx(&settings);
    }
}

unsafe fn add_control(
    parent: HWND,
    class: &str,
    text: &str,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    id: i32,
) -> HWND {
    let class_name = to_wide(class);
    let text = to_wide(text);
    let control = CreateWindowExW(
        0,
        class_name.as_ptr(),
        text.as_ptr(),
        style | WS_CHILD | WS_VISIBLE,
        x,
        y,
        width,
        height,
        parent,
        id as usize as *mut c_void as windows_sys::Win32::UI::WindowsAndMessaging::HMENU,
        windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()),
        std::ptr::null_mut(),
    );
    if !control.is_null() {
        theme::apply_font(control);
    }
    control
}

/// A bitmap and its pixels for the image list, from one rendered icon.
unsafe fn dib(bitmap: &crate::tray::Bitmap) -> Option<(HBITMAP, *mut c_void)> {
    let mut info: BITMAPINFO = std::mem::zeroed();
    info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    info.bmiHeader.biWidth = bitmap.width as i32;
    // A negative height requests a top-down bitmap, matching the pixel order of `Bitmap`.
    info.bmiHeader.biHeight = -(bitmap.height as i32);
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info.bmiHeader.biCompression = BI_RGB as u32;
    let mut bits: *mut c_void = std::ptr::null_mut();
    let colour = CreateDIBSection(
        std::ptr::null_mut(),
        &info,
        DIB_RGB_COLORS,
        &mut bits,
        std::ptr::null_mut(),
        0,
    );
    if colour.is_null() || bits.is_null() {
        return None;
    }
    std::ptr::copy_nonoverlapping(
        bitmap.pixels.as_ptr(),
        bits as *mut u8,
        bitmap.pixels.len(),
    );
    Some((colour, bits))
}

/// Supply the legacy AND mask as well as alpha: common-controls without v6 activation
/// ignores alpha and treats a null mask as an opaque rectangle.
unsafe fn add_image(images: isize, bitmap: &crate::tray::Bitmap) {
    use windows_sys::Win32::Graphics::Gdi::CreateBitmap;
    if let Some((colour, _)) = dib(bitmap) {
        let stride = ((bitmap.width as usize + 15) / 16) * 2;
        let mut mask_bits = vec![0u8; stride * bitmap.height as usize];
        for y in 0..bitmap.height as usize {
            for x in 0..bitmap.width as usize {
                if bitmap.pixels[(y * bitmap.width as usize + x) * 4 + 3] == 0 {
                    mask_bits[y * stride + x / 8] |= 0x80 >> (x % 8);
                }
            }
        }
        let mask = CreateBitmap(bitmap.width as i32, bitmap.height as i32, 1, 1,
            mask_bits.as_ptr() as *const c_void);
        ImageList_Add(images, colour, mask);
        if !mask.is_null() { DeleteObject(mask); }
        DeleteObject(colour);
    }
}

fn profile_bitmap(name: &str, size: u32) -> crate::tray::Bitmap {
    // Original 24-unit outline artwork, inset within the row's 32-unit hit target.
    // This deliberately does not reuse the tray's coloured, filled silhouettes.
    let mut lines: Vec<(f32, f32, f32, f32)> = Vec::new();
    let mut path = |points: &[(f32, f32)]| {
        for pair in points.windows(2) { lines.push((pair[0].0, pair[0].1, pair[1].0, pair[1].1)); }
    };
    match name {
        "day" | "sun" | "dawn" | "dusk" => {
            for step in 0..24 {
                let a = step as f32 * std::f32::consts::TAU / 24.0;
                let b = (step + 1) as f32 * std::f32::consts::TAU / 24.0;
                path(&[(12.0 + a.cos()*4.0, 12.0 + a.sin()*4.0), (12.0 + b.cos()*4.0, 12.0 + b.sin()*4.0)]);
            }
            for step in 0..8 {
                let a = step as f32 * std::f32::consts::TAU / 8.0;
                path(&[(12.0+a.cos()*7.0,12.0+a.sin()*7.0),(12.0+a.cos()*9.0,12.0+a.sin()*9.0)]);
            }
            if matches!(name, "dawn" | "dusk") { path(&[(3.0,19.0),(21.0,19.0)]); }
        }
        "night" | "moon" => path(&[(15.0,3.0),(10.0,4.0),(6.0,8.0),(5.0,13.0),(8.0,18.0),(13.0,20.0),(18.0,18.0),(21.0,14.0),(16.0,15.0),(12.0,12.0),(11.0,8.0),(15.0,3.0)]),
        "coding" => { path(&[(8.0,6.0),(3.0,12.0),(8.0,18.0)]); path(&[(16.0,6.0),(21.0,12.0),(16.0,18.0)]); path(&[(14.0,4.0),(10.0,20.0)]); }
        "reading" | "book" => { path(&[(12.0,6.0),(7.0,4.0),(3.0,5.0),(3.0,18.0),(7.0,17.0),(12.0,19.0),(17.0,17.0),(21.0,18.0),(21.0,5.0),(17.0,4.0),(12.0,6.0),(12.0,19.0)]); }
        "work" => { path(&[(3.0,8.0),(21.0,8.0),(21.0,20.0),(3.0,20.0),(3.0,8.0)]); path(&[(8.0,8.0),(8.0,4.0),(16.0,4.0),(16.0,8.0)]); path(&[(3.0,12.0),(12.0,15.0),(21.0,12.0)]); }
        "eco" => { path(&[(4.0,20.0),(17.0,7.0)]); path(&[(6.0,17.0),(4.0,12.0),(7.0,6.0),(20.0,3.0),(18.0,16.0),(12.0,20.0),(6.0,17.0)]); }
        "movie" => { path(&[(4.0,4.0),(20.0,4.0),(20.0,20.0),(4.0,20.0),(4.0,4.0)]); path(&[(10.0,8.0),(16.0,12.0),(10.0,16.0),(10.0,8.0)]); }
        "gaming" => { path(&[(7.0,7.0),(17.0,7.0),(21.0,17.0),(18.0,19.0),(14.0,15.0),(10.0,15.0),(6.0,19.0),(3.0,17.0),(7.0,7.0)]); path(&[(6.0,11.0),(10.0,11.0)]); path(&[(8.0,9.0),(8.0,13.0)]); path(&[(16.0,10.0),(17.0,11.0)]); }
        "custom" => { for (y, knob) in [(6.0,9.0),(12.0,16.0),(18.0,7.0)] { path(&[(3.0,y),(21.0,y)]); path(&[(knob,y-2.0),(knob,y+2.0)]); } }
        "focus" => { for (x,y,sx,sy) in [(3.0,3.0,1.0,1.0),(21.0,3.0,-1.0,1.0),(3.0,21.0,1.0,-1.0),(21.0,21.0,-1.0,-1.0)] { path(&[(x,y+sy*5.0),(x,y),(x+sx*5.0,y)]); } }
        "photo" => { path(&[(3.0,7.0),(8.0,7.0),(10.0,4.0),(15.0,4.0),(17.0,7.0),(21.0,7.0),(21.0,20.0),(3.0,20.0),(3.0,7.0)]); path(&[(9.0,10.0),(16.0,10.0),(16.0,17.0),(9.0,17.0),(9.0,10.0)]); }
        _ => { path(&[(3.0,4.0),(21.0,4.0),(21.0,17.0),(3.0,17.0),(3.0,4.0)]); path(&[(12.0,17.0),(12.0,21.0)]); path(&[(8.0,21.0),(16.0,21.0)]); }
    }
    let mut bitmap = crate::tray::Bitmap { width: size, height: size, pixels: vec![0; (size*size*4) as usize] };
    for y in 0..size { for x in 0..size {
        let px = (x as f32 + 0.5) * 32.0 / size as f32 - 4.0;
        let py = (y as f32 + 0.5) * 32.0 / size as f32 - 4.0;
        let hit = lines.iter().any(|&(ax,ay,bx,by)| {
            let dx=bx-ax; let dy=by-ay;
            let t=(((px-ax)*dx+(py-ay)*dy)/(dx*dx+dy*dy)).clamp(0.0,1.0);
            (px-ax-t*dx).powi(2)+(py-ay-t*dy).powi(2) <= 0.75f32.powi(2)
        });
        if hit { let offset=((y*size+x)*4) as usize; bitmap.pixels[offset..offset+4].copy_from_slice(&[theme::TEXT.2,theme::TEXT.1,theme::TEXT.0,255]); }
    } }
    bitmap
}

/// The marker: a filled dot on a transparent square, the same accent colour at every size.
fn marker_bitmap(size: u32) -> crate::tray::Bitmap {
    let mut bitmap = crate::tray::Bitmap {
        width: size,
        height: size,
        pixels: vec![0; (size * size * 4) as usize],
    };
    let centre = size as f32 / 2.0;
    let radius = size as f32 * 0.28;
    // Four by four samples per pixel: a dot this small is all edge, and a hard edge at 16 pixels reads
    // as a square rather than a dot.
    const SAMPLES: i32 = 4;
    for y in 0..size as i32 {
        for x in 0..size as i32 {
            let mut covered = 0;
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let dx = x as f32 + (sx as f32 + 0.5) / SAMPLES as f32 - centre;
                    let dy = y as f32 + (sy as f32 + 0.5) / SAMPLES as f32 - centre;
                    if dx * dx + dy * dy <= radius * radius {
                        covered += 1;
                    }
                }
            }
            if covered == 0 {
                continue;
            }
            let alpha = (covered * 255 / (SAMPLES * SAMPLES)) as u8;
            let offset = ((y as u32 * size + x as u32) * 4) as usize;
            // BGRA, premultiplied by the coverage so the edge fades into whatever is behind it.
            let mix = |channel: u8| (channel as u32 * alpha as u32 / 255) as u8;
            bitmap.pixels[offset] = mix(0xEB);
            bitmap.pixels[offset + 1] = mix(0x6F);
            bitmap.pixels[offset + 2] = mix(0x2F);
            bitmap.pixels[offset + 3] = alpha;
        }
    }
    bitmap
}

impl Flyout {
    /// Create and show the popup for `content`, anchored to the tray icon at `anchor`.
    ///
    /// `target` is the monitor slot the choice is reported for; `choose` runs on the UI thread and
    /// must not block.
    pub fn open(
        owner: HWND,
        anchor: Option<RECT>,
        content: Content,
        target: usize,
        user: *mut c_void,
        choose: fn(*mut c_void, usize, usize),
    ) -> Option<Box<Flyout>> {
        unsafe {
            register_class();
            init_common_controls();
            let dpi = GetDpiForSystem().max(96);
            let metrics = Metrics::new(dpi);
            let rows = content.items.len().max(1);
            let width = metrics.width;
            let height = metrics.height(rows);

            let mut flyout = Box::new(Flyout {
                window: std::ptr::null_mut(),
                anchor,
                title: std::ptr::null_mut(),
                list: std::ptr::null_mut(),
                status: std::ptr::null_mut(),
                images: 0,
                items: content.items.clone(),
                target,
                user,
                choose,
            });

            let class_name = to_wide(FLYOUT_CLASS);
            let title = to_wide(&content.title);
            let window = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                width,
                height,
                owner,
                std::ptr::null_mut(),
                windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()),
                &mut *flyout as *mut Flyout as *const c_void,
            );
            if window.is_null() {
                return None;
            }
            flyout.window = window;

            let title_control = add_control(
                window,
                "STATIC",
                &content.title,
                0,
                metrics.margin,
                metrics.title_top(),
                width - 2 * metrics.margin - metrics.title_height,
                metrics.title_height,
                TITLE_ID,
            );
            flyout.title = title_control;
            theme::apply_native_control(title_control);
            let close = add_control(window, "BUTTON", "Close window", WS_TABSTOP,
                width - metrics.margin - metrics.title_height, metrics.title_top(),
                metrics.title_height, metrics.title_height, super::chrome::CLOSE);
            theme::apply_native_control(close);

            let list = add_control(
                window,
                LISTVIEW_CLASS,
                &content.title,
                LVS_REPORT
                    | LVS_SINGLESEL
                    | LVS_SHOWSELALWAYS
                    | LVS_NOCOLUMNHEADER
                    | LVS_SHAREIMAGELISTS
                    | WS_TABSTOP,
                metrics.margin,
                metrics.list_top(),
                width - 2 * metrics.margin,
                metrics.list_height(rows),
                LIST_ID,
            );
            if list.is_null() {
                crate::log_error!("the flyout list view could not be created");
                return None;
            }
            flyout.list = list;
            theme::apply_native_control(list);
            SendMessageW(list, LVM_SETBKCOLOR, 0, theme::colorref(theme::SURFACE) as isize);
            SendMessageW(list, LVM_SETTEXTCOLOR, 0, theme::colorref(theme::TEXT) as isize);
            SendMessageW(list, LVM_SETTEXTBKCOLOR, 0, theme::colorref(theme::SURFACE) as isize);
            SendMessageW(
                list,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                0,
                (LVS_EX_FULLROWSELECT | LVS_EX_SUBITEMIMAGES | LVS_EX_DOUBLEBUFFER) as isize,
            );

            // One image list serves every row: a blank, the current marker, and one image per profile.
            let size = metrics.icon as u32;
            let images: isize = ImageList_Create(
                size as i32,
                size as i32,
                0x0020 | 0x0001, // ILC_COLOR32 | ILC_MASK
                (content.items.len() + IMAGES_FIXED) as i32,
                0,
            );
            if images == 0 {
                crate::log_error!("the flyout image list could not be created");
                return None;
            }
            flyout.images = images;
            for bitmap in [marker_bitmap(size)] {
                add_image(images, &bitmap);
            }
            for item in &content.items {
                let bitmap = profile_bitmap(&item.icon, size);
                add_image(images, &bitmap);
            }
            SendMessageW(list, LVM_SETIMAGELIST, LVSIL_SMALL, images);

            // Hidden native state metadata, then the full-width profile action with its line icon.
            for (index, (label, width)) in [
                ("", metrics.state_column),
                ("Profile", width - 2 * metrics.margin - metrics.state_column - 4),
            ]
            .iter()
            .enumerate()
            {
                let mut column: LVCOLUMNW = std::mem::zeroed();
                column.mask = 0x0002; // LVCF_WIDTH
                column.cx = *width;
                let mut text = to_wide(label);
                if !label.is_empty() {
                    column.mask |= 0x0001; // LVCF_TEXT
                    column.pszText = text.as_mut_ptr();
                }
                SendMessageW(list, LVM_INSERTCOLUMNW, index, &mut column as *mut LVCOLUMNW as isize);
                // The label vector only has to live for the duration of the call.
                std::mem::forget(text);
            }

            for (index, item) in content.items.iter().enumerate() {
                let mut marker = to_wide(marker_text(&item.state));
                let mut row: LVITEMW = std::mem::zeroed();
                row.mask = LVIF_TEXT | LVIF_IMAGE | LVIF_PARAM;
                row.iItem = index as i32;
                row.pszText = marker.as_mut_ptr();
                row.iImage = if item.state == State::Current {
                    IMAGE_CURRENT
                } else {
                    IMAGE_NONE
                };
                row.lParam = index as isize;
                SendMessageW(list, LVM_INSERTITEMW, 0, &row as *const LVITEMW as isize);
                std::mem::forget(marker);

                let mut name = to_wide(&item_text(&item.name, &item.state));
                let mut subitem: LVITEMW = std::mem::zeroed();
                subitem.mask = LVIF_TEXT | LVIF_IMAGE;
                subitem.iItem = index as i32;
                subitem.iSubItem = 1;
                subitem.pszText = name.as_mut_ptr();
                subitem.iImage = (IMAGES_FIXED + index) as i32;
                SendMessageW(list, LVM_SETITEMW, 0, &subitem as *const LVITEMW as isize);
                std::mem::forget(name);
            }

            // Focus the first row so the keyboard works immediately; the selection stays empty, which
            // keeps "focused" visibly distinct from "current".
            let mut state: LVITEMW = std::mem::zeroed();
            state.mask = LVIF_STATE;
            state.state = LVIS_FOCUSED;
            state.stateMask = LVIS_FOCUSED;
            SendMessageW(list, LVM_SETITEMSTATE, 0, &state as *const LVITEMW as isize);

            let status = add_control(
                window,
                "STATIC",
                "",
                0,
                metrics.margin,
                metrics.status_top(rows),
                width - 2 * metrics.margin,
                metrics.status_height,
                STATUS_ID,
            );
            flyout.status = status;
            theme::apply_native_control(status);
            theme::apply_window(window);

            // The anchor is the icon rectangle when the shell can report one, and the pointer
            // otherwise, which is where the user just clicked.
            let anchor_rect = anchor.unwrap_or_else(|| {
                let mut pointer = POINT { x: 0, y: 0 };
                GetCursorPos(&mut pointer);
                RECT {
                    left: pointer.x,
                    top: pointer.y,
                    right: pointer.x,
                    bottom: pointer.y,
                }
            });
            let corner = POINT {
                x: (anchor_rect.left + anchor_rect.right) / 2,
                y: (anchor_rect.top + anchor_rect.bottom) / 2,
            };
            let work = work_area(MonitorFromPoint(corner, MONITOR_DEFAULTTONEAREST)).unwrap_or(RECT {
                left: 0,
                top: 0,
                right: GetSystemMetrics(SM_CXSCREEN),
                bottom: GetSystemMetrics(SM_CYSCREEN),
            });
            let (x, y) = place_with_gap(anchor_rect, width, height, work, (12 * dpi / 96) as i32);

            SetWindowPos(
                window,
                std::ptr::null_mut(),
                x,
                y,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            if !cfg!(test) {
                ShowWindow(window, SW_SHOW);
                // The popup needs the foreground to receive the keyboard and to notice focus loss.
                SetForegroundWindow(window);
                SetFocus(list);
            }
            Some(flyout)
        }
    }

    pub fn window_id(&self) -> isize {
        self.window as isize
    }

    pub fn target(&self) -> usize {
        self.target
    }

    /// Replace one row's state: the leading marker and the status line, never the profile name.
    pub fn set_state(&mut self, index: usize, state: State) {
        if index >= self.items.len() && !(index == usize::MAX && state == State::Pending) {
            return;
        }
        if state == State::Pending {
            // Once writes start, the old readback is no longer a current-state guarantee.
            // Update the native marker too, without touching the list's focus or selection.
            for previous in 0..self.items.len() {
                if previous != index && self.items[previous].state == State::Current {
                    self.set_state(previous, State::Normal);
                }
            }
            if index == usize::MAX {
                self.set_status("Applying profile; outcome pending.");
                return;
            }
        }
        let Some(item) = self.items.get_mut(index) else {
            return;
        };
        item.state = state.clone();
        unsafe {
            let mut marker = to_wide(marker_text(&state));
            let mut row: LVITEMW = std::mem::zeroed();
            row.mask = LVIF_TEXT | LVIF_IMAGE;
            row.iItem = index as i32;
            row.iSubItem = 0;
            row.pszText = marker.as_mut_ptr();
            row.iImage = if state == State::Current {
                IMAGE_CURRENT
            } else {
                IMAGE_NONE
            };
            SendMessageW(self.list, LVM_SETITEMW, 0, &row as *const LVITEMW as isize);
            std::mem::forget(marker);
        }
        let line = status_text(&state, &item.name);
        self.set_status(&line);
    }

    /// The short status line: what is happening now, or why the last attempt failed.
    pub fn set_status(&mut self, text: &str) {
        if self.status.is_null() {
            return;
        }
        let text = to_wide(text);
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::SetWindowTextW(self.status, text.as_ptr());
        }
    }

    /// Bring the rows in line with state that was just re-read.
    ///
    /// Rows are matched by profile id, so the marker follows the coordinator's answer rather than the
    /// row the user last clicked. A registry that gained or lost a profile needs new rows, which this
    /// call refuses instead of half-applying: it returns false and leaves the window as it was.
    pub fn sync(&mut self, content: &Content) -> bool {
        if self.items.len() != content.items.len() {
            return false;
        }
        for (index, fresh) in content.items.iter().enumerate() {
            if self.items[index].id != fresh.id {
                return false;
            }
        }
        for (index, fresh) in content.items.iter().enumerate() {
            if self.items[index].state != fresh.state {
                self.set_state(index, fresh.state.clone());
            }
        }
        true
    }

    /// How many rows the popup shows.
    pub fn item_count(&self) -> usize {
        self.items.len()
    }

    pub fn is_open(&self) -> bool {
        !self.window.is_null() && unsafe { IsWindow(self.window) != 0 }
    }

    /// Close the popup because of a key that reached one of its children.
    ///
    /// Returns true when the key was addressed to this popup, so the caller knows the message was
    /// consumed. The check walks up from the message's window with `GetAncestor`, which is what makes
    /// the focused list view and the status line both count as part of the popup.
    pub fn dismiss_from(&self, target: HWND) -> bool {
        if self.window.is_null() || target.is_null() {
            return false;
        }
        let belongs = unsafe {
            target == self.window
                || windows_sys::Win32::UI::WindowsAndMessaging::GetAncestor(
                    target,
                    windows_sys::Win32::UI::WindowsAndMessaging::GA_ROOT,
                ) == self.window
        };
        if !belongs {
            return false;
        }
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(self.window, 0x0010, 0, 0);
        }
        true
    }
}

unsafe fn work_area(monitor: HMONITOR) -> Option<RECT> {
    if monitor.is_null() {
        return None;
    }
    let mut info: MONITORINFO = std::mem::zeroed();
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(monitor, &mut info) == 0 {
        return None;
    }
    Some(info.rcWork)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_content() -> Content {
        Content { title: "Profiles".into(), items: vec![
            Item { id: "day".into(), name: "Day".into(), icon: "sun".into(), state: State::Current },
            Item { id: "night".into(), name: "Night".into(), icon: "moon".into(), state: State::Normal },
            Item { id: "reading".into(), name: "Reading".into(), icon: "book".into(), state: State::Normal },
        ] }
    }

    fn fixture() -> Box<Flyout> {
        crate::win::ui::init_dpi();
        Flyout::open(std::ptr::null_mut(), Some(RECT {left: 700, top: 400, right: 720, bottom: 420}),
            fixture_content(), 0, std::ptr::null_mut(), |_, _, _| {}).expect("native flyout fixture")
    }

    #[test]
    fn flyout_icons_are_monochrome_line_art_not_tray_silhouettes() {
        for name in ["day", "night", "reading", "coding", "work", "eco"] {
            let icon = profile_bitmap(name, 32);
            assert!(icon.painted() > 15);
            assert_ne!(icon.pixels, crate::tray::render(crate::tray::Glyph::from_name(name), None, 32).pixels);
            for pixel in icon.pixels.chunks_exact(4).filter(|pixel| pixel[3] > 0) {
                assert_eq!(&pixel[..3], &[theme::TEXT.2, theme::TEXT.1, theme::TEXT.0]);
            }
        }
    }

    #[test]
    fn compact_actions_do_not_reserve_a_leading_state_column() {
        let flyout = fixture();
        let mut column: LVCOLUMNW = unsafe { std::mem::zeroed() };
        column.mask = 2;
        unsafe { SendMessageW(flyout.list, 0x105F, 0, &mut column as *mut _ as isize); }
        assert_eq!(column.cx, 0, "state metadata must not consume a report-style column");
        assert!(Metrics::new(96).row_height >= 32, "profile actions need comfortable pointer targets");
    }

    #[test]
    fn popup_floats_twelve_logical_pixels_from_taskbar() {
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1032 };
        let anchor = RECT { left: 1860, top: 1044, right: 1880, bottom: 1064 };
        assert_eq!(place(anchor, 300, 200, work).1 + 200, work.bottom - 12);
    }

    #[test]
    fn native_images_preserve_transparent_pixels_on_light_and_dark_backgrounds() {
        use windows_sys::Win32::Graphics::Gdi::{CreateCompatibleDC, DeleteDC, SelectObject};
        use windows_sys::Win32::UI::Controls::ImageList_Draw;
        let flyout = fixture();
        let size = Metrics::new(unsafe { GetDpiForSystem() }.max(96)).icon as u32;
        let sources = std::iter::once(marker_bitmap(size)).chain(fixture_content().items.iter()
            .map(|item| profile_bitmap(&item.icon, size)))
            .collect::<Vec<_>>();
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            assert!(!dc.is_null());
            for background in [[247u8, 243, 239, 255], [31u8, 27, 23, 255]] {
                for (image, source) in sources.iter().enumerate() {
                    let canvas = crate::tray::Bitmap { width: size, height: size,
                        pixels: background.repeat((size * size) as usize) };
                    let (bitmap, bits) = dib(&canvas).unwrap();
                    let previous = SelectObject(dc, bitmap);
                    assert_ne!(ImageList_Draw(flyout.images, image as i32, dc, 0, 0, 1), 0);
                    let output = std::slice::from_raw_parts(bits as *const u8, canvas.pixels.len());
                    let mut changed_transparent = 0;
                    for (original, drawn) in source.pixels.chunks_exact(4).zip(output.chunks_exact(4)) {
                        if original[3] == 0 && drawn[..3] != background[..3] {
                            changed_transparent += 1;
                        }
                    }
                    SelectObject(dc, previous);
                    DeleteObject(bitmap);
                    assert_eq!(changed_transparent, 0,
                        "native image {image} paints transparent pixels over {background:?}");
                }
            }
            DeleteDC(dc);
        }
        // The tray-size path uses the same image-list importer, including WORD-aligned
        // monochrome scanlines at widths that are not a multiple of sixteen.
        for size in [16, 20, 32] {
            for name in ["monitor", "custom", "day", "night", "dawn", "dusk", "coding",
                "reading", "movie", "gaming", "work", "presentation", "photo", "eco", "focus"] {
                let source = crate::tray::render(crate::tray::Glyph::from_name(name), None, size);
                unsafe {
                    let images = ImageList_Create(size as i32, size as i32, 0x21, 1, 0);
                    assert_ne!(images, 0);
                    add_image(images, &source);
                    let background = [241u8, 239, 237, 255];
                    let canvas = crate::tray::Bitmap { width: size, height: size,
                        pixels: background.repeat((size * size) as usize) };
                    let (bitmap, bits) = dib(&canvas).unwrap();
                    let dc = CreateCompatibleDC(std::ptr::null_mut());
                    let previous = SelectObject(dc, bitmap);
                    assert_ne!(ImageList_Draw(images, 0, dc, 0, 0, 1), 0);
                    let output = std::slice::from_raw_parts(bits as *const u8, canvas.pixels.len());
                    let preserved = source.pixels.chunks_exact(4).zip(output.chunks_exact(4))
                        .all(|(src, dst)| src[3] != 0 || dst[..3] == background[..3]);
                    let visible = output.chunks_exact(4).any(|pixel| pixel[..3] != background[..3]);
                    SelectObject(dc, previous);
                    DeleteObject(bitmap);
                    DeleteDC(dc);
                    ImageList_Destroy(images);
                    assert!(preserved && visible, "{name} at {size}px must be visible without an opaque background");
                }
            }
        }
    }

    #[test]
    fn the_image_list_remains_owned_by_flyout_after_native_window_destruction() {
        use windows_sys::Win32::UI::Controls::ImageList_GetImageCount;
        use windows_sys::Win32::UI::WindowsAndMessaging::GWL_STYLE;

        let flyout = fixture();
        unsafe {
            // Flyout::drop owns this handle even when Escape destroys the native window first.
            assert_ne!(GetWindowLongPtrW(flyout.list, GWL_STYLE) as u32 & 0x0040, 0,
                "LVS_SHAREIMAGELISTS must prevent the list view from freeing Flyout's image list");
            assert_ne!(DestroyWindow(flyout.window), 0);
            assert_eq!(ImageList_GetImageCount(flyout.images), (IMAGES_FIXED + flyout.items.len()) as i32,
                "native window destruction must leave the image list alive until Flyout::drop");
        }
    }

    #[test]
    fn the_native_profile_list_has_a_name() {
        let flyout = fixture();
        let mut text = [0u16; 128];
        let length = unsafe {windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextW(flyout.list, text.as_mut_ptr(), text.len() as i32)};
        assert_eq!(String::from_utf16_lossy(&text[..length as usize]), "Profiles");
    }

    #[test]
    fn deactivation_away_from_tray_anchor_destroys_the_popup() {
        let flyout = Flyout::open(std::ptr::null_mut(),
            Some(RECT { left: -30000, top: -30000, right: -29980, bottom: -29980 }),
            fixture_content(), 0, std::ptr::null_mut(), |_, _, _| panic!("dismissal cannot apply")).unwrap();
        unsafe { SendMessageW(flyout.window, 0x0006, 0, 0); }
        assert!(!flyout.is_open(), "ordinary focus loss must not retain an actionable popup");
    }

    #[test]
    fn escape_from_the_focused_list_dismisses_without_choosing() {
        fn choose(user: *mut c_void, _: usize, _: usize) { unsafe { *(user as *mut bool) = true; } }
        let mut chosen = false;
        let flyout = Flyout::open(std::ptr::null_mut(), None, fixture_content(), 0,
            &mut chosen as *mut _ as *mut c_void, choose).unwrap();
        unsafe {SendMessageW(flyout.list, 0x0100, VK_ESCAPE, 0);}
        assert!(!flyout.is_open(), "Escape on the list must dismiss its popup");
        assert!(!chosen, "dismissal must never apply a profile");
    }

    #[test]
    fn list_arrow_and_enter_choose_the_focused_row_not_the_current_profile() {
        fn choose(user: *mut c_void, monitor: usize, row: usize) { unsafe {*(user as *mut Option<(usize, usize)>) = Some((monitor, row));} }
        let mut chosen = None;
        let flyout = Flyout::open(std::ptr::null_mut(), None, fixture_content(), 7,
            &mut chosen as *mut _ as *mut c_void, choose).unwrap();
        unsafe {
            let control = windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x11);
            let shift = windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x10);
            let alt = windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x12);
            SendMessageW(flyout.list, 0x0100, 0x28, 0); // VK_DOWN reaches the real list-view control.
            assert_eq!(SendMessageW(flyout.list, LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED as isize), 1,
                "Down must move focus; modifier state: ctrl={control}, shift={shift}, alt={alt}; list alive={}", IsWindow(flyout.list));
            assert_eq!(flyout.items[0].state, State::Current);
            SendMessageW(flyout.list, 0x0100, VK_RETURN, 0);
        }
        assert_eq!(chosen, Some((7usize, 1usize)));
    }

    #[test]
    fn pending_clears_previous_current_marker_without_moving_keyboard_focus() {
        let mut flyout = fixture();
        flyout.set_state(1, State::Pending);
        assert_eq!(flyout.items[0].state, State::Normal,
            "a profile being written invalidates the previous verified current state");
        unsafe {
            let mut row: LVITEMW = std::mem::zeroed();
            row.mask = LVIF_IMAGE;
            row.iItem = 0;
            assert_ne!(SendMessageW(flyout.list, 0x104B, 0, &mut row as *mut _ as isize), 0);
            assert_eq!(row.iImage, IMAGE_NONE, "the native current marker must clear too");
            assert_eq!(SendMessageW(flyout.list, LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED as isize), 0,
                "pending must not select or focus the requested profile");
        }
        assert_eq!(flyout.items[1].state, State::Pending);
    }

    #[test]
    fn pending_without_a_known_row_clears_current_marker_and_reports_generic_progress() {
        let mut flyout = fixture();
        flyout.set_state(usize::MAX, State::Pending);
        assert_eq!(flyout.items[0].state, State::Normal);
        let mut text = [0u16; 128];
        let length = unsafe {windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextW(
            flyout.status, text.as_mut_ptr(), text.len() as i32)};
        assert_eq!(String::from_utf16_lossy(&text[..length as usize]), "Applying profile; outcome pending.");
    }

    #[test]
    fn native_flyout_metadata() {
        let flyout = fixture();
        unsafe { crate::win::ui::emit_control_metadata("flyout", flyout.window); }
    }

    const WORK: RECT = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };

    #[test]
    fn the_header_names_the_monitor_with_the_same_index_as_the_badge() {
        assert_eq!(heading(2, 2, "MSI MAG275R", false), "Monitor 2 \u{2014} MSI MAG275R");
        // One monitor with the name preference off: a neutral heading, no name to omit.
        assert_eq!(heading(1, 1, "MSI MAG275R", false), "Profiles");
        assert_eq!(heading(1, 1, "MSI MAG275R", true), "MSI MAG275R");
        // Several monitors are always identified, whatever the preference says.
        assert_eq!(heading(1, 3, "MSI MAG275R", false), "Monitor 1 \u{2014} MSI MAG275R");
    }

    #[test]
    fn a_row_caption_is_the_profile_name_and_nothing_else() {
        // Names stay stable: an operation in flight must not rewrite a row's text.
        for state in [
            State::Normal,
            State::Current,
            State::Pending,
            State::Failed(String::from("busy")),
        ] {
            assert_eq!(item_text("Night", &state), "Night", "{state:?}");
        }
    }

    #[test]
    fn the_current_marker_is_separate_from_focus_and_selection() {
        // The marker is a leading column with its own accessible name, not the list view's selection.
        assert_eq!(marker_text(&State::Current), "Current");
        for state in [State::Normal, State::Pending, State::Failed(String::from("x"))] {
            assert_eq!(marker_text(&state), "");
        }
    }

    #[test]
    fn pending_and_failed_operations_use_the_status_line() {
        assert_eq!(status_text(&State::Normal, "Night"), "");
        assert_eq!(status_text(&State::Current, "Night"), "");
        assert_eq!(status_text(&State::Pending, "Night"), "Applying Night\u{2026}");
        assert_eq!(
            status_text(&State::Failed(String::from("verification_failed")), "Night"),
            "Night: verification_failed"
        );
    }

    #[test]
    fn a_popup_opens_below_the_icon_and_inside_the_work_area() {
        let anchor = RECT {
            left: 100,
            top: 20,
            right: 120,
            bottom: 40,
        };
        assert_eq!(place(anchor, 260, 200, WORK), (100, 52));
    }

    #[test]
    fn an_icon_at_the_bottom_right_flips_the_popup_above_the_taskbar() {
        // An overflow-tray icon: bottom-right corner, taskbar occupying the last 48 pixels.
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        let anchor = RECT {
            left: 1860,
            top: 1044,
            right: 1880,
            bottom: 1064,
        };
        let (x, y) = place(anchor, 260, 200, work);
        // Entirely visible: neither off the right edge nor under the taskbar.
        assert!(x + 260 <= work.right, "x={x}");
        assert!(y + 200 <= work.bottom, "y={y}");
        assert!(y >= work.top);
        // Above the icon, with a visible floating gap from the work-area/taskbar edge.
        assert!(y < anchor.top, "y={y}");
        assert_eq!(y, work.bottom - 200 - 12);
    }

    #[test]
    fn negative_desktop_coordinates_are_handled_without_special_cases() {
        // A display to the left of the primary one has negative coordinates.
        let work = RECT {
            left: -1920,
            top: -200,
            right: 0,
            bottom: 880,
        };
        let anchor = RECT {
            left: -1900,
            top: -180,
            right: -1880,
            bottom: -160,
        };
        let (x, y) = place(anchor, 260, 200, work);
        assert_eq!((x, y), (-1900, -148));
    }

    #[test]
    fn a_popup_taller_than_the_work_area_is_clamped_to_its_top() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        };
        let anchor = RECT {
            left: 700,
            top: 500,
            right: 720,
            bottom: 520,
        };
        let (x, y) = place(anchor, 260, 900, work);
        assert_eq!(x, 800 - 260 - 12);
        assert_eq!(y, 12);
    }

    #[test]
    fn metrics_scale_with_dpi() {
        let low = Metrics::new(96);
        let high = Metrics::new(192);
        assert_eq!(low.width, 340);
        assert_eq!(high.width, 680);
        assert!(high.height(3) > low.height(3));
        // The rows fit inside the window at either scale, with room for the status line.
        for metrics in [Metrics::new(96), Metrics::new(144), Metrics::new(192)] {
            assert!(metrics.height(3) > metrics.status_top(3));
            assert!(metrics.status_top(3) > metrics.list_top());
            // The state column leaves room for the profile column.
            assert!(metrics.state_column < metrics.width - 2 * metrics.margin);
        }
    }

    #[test]
    fn the_marker_bitmap_is_a_transparent_square_with_one_solid_dot() {
        let marker = marker_bitmap(16);
        assert_eq!(marker.width, 16);
        assert_eq!(marker.pixels.len(), 16 * 16 * 4);
        // Corners stay transparent, the centre is opaque.
        let corner = 0usize;
        assert_eq!(marker.pixels[corner + 3], 0);
        let centre = ((8 * 16 + 8) * 4) as usize;
        assert_eq!(marker.pixels[centre + 3], 255);
        // And it is the accent colour, so it does not depend on a system colour that High Contrast
        // would replace with something invisible.
        assert_eq!(&marker.pixels[centre..centre + 3], &[0xEB, 0x6F, 0x2F]);
    }

    #[test]
    fn the_marker_edge_is_antialiased_instead_of_a_hard_square() {
        // At tray and row sizes a dot is almost entirely edge. Without coverage blending the marker
        // reads as a solid square rather than a dot, which is a defect a screenshot shows and a
        // geometry test does not.
        let marker = marker_bitmap(16);
        let partial = (0..16 * 16)
            .map(|index| marker.pixels[index * 4 + 3])
            .filter(|alpha| *alpha > 0 && *alpha < 255)
            .count();
        assert!(partial >= 8, "only {partial} antialiased pixels");
        // The dot stays centred and does not grow to fill the cell it is drawn in.
        let opaque = (0..16 * 16)
            .map(|index| marker.pixels[index * 4 + 3])
            .filter(|alpha| *alpha == 255)
            .count();
        assert!(opaque < 16 * 16 / 2, "{opaque} opaque pixels is not a dot");
    }
}
