//! The settings window.
//!
//! One ordinary native dialog, modeless so the resident instance keeps serving while it is open. It is
//! built from a dialog template held in memory rather than by composing child windows by hand, because
//! that is what gives the window its standard frame, its system font, its themed controls, Tab
//! navigation, the default-button and Escape behaviour, and the dialog keyboard semantics an
//! accessibility client expects. `Common-Controls` v6 is activated for the process in
//! `res/broiler.manifest`, so the controls are drawn by the themed implementation.
//!
//! The window decides nothing. Every action is reported to the caller, which performs it and then
//! calls [`Settings::set_snapshot`] with what the coordinator ended up holding; a refused save
//! therefore cannot leave the window claiming a value that was never written.
//!
//! Startup uses a separately installed owner callback; without it the control stays disabled. Its
//! check state always follows the effective registration snapshot, not a speculative preference.

use std::ffi::c_void;

use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    FillRect, GetMonitorInfoW, HDC, MonitorFromPoint, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateDialogIndirectParamW, DestroyWindow, GetClientRect, GetDlgItem, GetSystemMetrics, GetWindowLongPtrW,
    GetWindowRect, IsWindow, SendMessageW, SetForegroundWindow, SetWindowLongPtrW,
    SetWindowPos, SetWindowTextW, ShowWindow, DLGTEMPLATE, GWLP_USERDATA, SM_CXSCREEN, SM_CYSCREEN,
    SWP_NOACTIVATE, SWP_NOZORDER, SW_SHOW, WS_CHILD, WS_VISIBLE,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;

use crate::config::settings::LeftClick;
use crate::win::theme;
use crate::win::wide::to_wide;

// ---------------------------------------------------------------------------
// Control identifiers. `WM_COMMAND` reports these, and IDCANCEL is what Escape sends.
// ---------------------------------------------------------------------------

pub const COMBO: i32 = 100;
pub const STARTUP_BOX: i32 = 101;
pub const MONITOR_NAME_BOX: i32 = 102;
pub const SELECT_MONITORS: i32 = 103;
pub const OPEN_PROFILES: i32 = 104;
pub const RELOAD_PROFILES: i32 = 105;
pub const OPEN_REPOSITORY: i32 = 106;
/// `IDCANCEL`: the close box and Escape both end here.
pub const CLOSE: i32 = 2; // IDCANCEL
const STATUS: i32 = 107;
const SUMMARY: i32 = 108;

// Dialog and control styles, from `winuser.h` and `commctrl.h`.
const WS_POPUP: u32 = 0x8000_0000;
const WS_CAPTION: u32 = 0x00C0_0000;
const WS_SYSMENU: u32 = 0x0008_0000;
const WS_CLIPCHILDREN: u32 = 0x0200_0000;
const WS_TABSTOP: u32 = 0x0001_0000;
const WS_VSCROLL: u32 = 0x0020_0000;
const DS_SETFONT: u32 = 0x0000_0040;
const DS_MODALFRAME: u32 = 0x0000_0080;
/// `BS_AUTOCHECKBOX`.
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BS_PUSHBUTTON: u32 = 0x0000;
const BS_DEFPUSHBUTTON: u32 = 0x0001;
/// An editable combo box with a drop-down list. Named so a test can assert the selector is not this.
pub const CBS_DROPDOWN: u32 = 0x0002;
/// A drop-down list that is not editable. This is the one the settings window uses.
pub const CBS_DROPDOWNLIST: u32 = 0x0003;
/// The list part keeps its own height instead of being sized to fit an edit field.
const CBS_NOINTEGRALHEIGHT: u32 = 0x0040;
/// `SS_LEFT`.
const SS_LEFT: u32 = 0x0000;

const WM_INITDIALOG: u32 = 0x0110;
const WM_COMMAND: u32 = 0x0111;
const WM_CLOSE: u32 = 0x0010;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_CTLCOLORBTN: u32 = 0x0135;
const WM_CTLCOLORSTATIC: u32 = 0x0138;
const WM_CTLCOLORDLG: u32 = 0x0136;
const CBN_SELCHANGE: u16 = 1;
const BN_CLICKED: u16 = 0;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETCURSEL: u32 = 0x0147;
const BM_GETCHECK: u32 = 0x00F0;
const BM_SETCHECK: u32 = 0x00F1;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// What the window asks its owner to do. The owner performs it and reports the outcome back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// The user changed the left-click behaviour; the value is the one to store.
    LeftClick(LeftClick),
    /// The user changed `tray.always_show_monitor_name`.
    AlwaysShowMonitorName(bool),
    /// The user asked for the monitor selection dialog.
    SelectMonitors,
    /// The user asked for the profiles directory.
    OpenProfiles,
    /// The user asked the coordinator to re-read the profiles directory.
    ReloadProfiles,
    /// The user asked for the repository page.
    OpenRepository,
    /// The user closed the window.
    Close,
}

/// The state the window shows when it opens, and again after every action.
#[derive(Clone, Debug)]
pub struct Snapshot {
    /// Current left-click behaviour.
    pub left_click: LeftClick,
    /// Current `tray.always_show_monitor_name`.
    pub always_show_monitor_name: bool,
    /// How many monitors this instance controls, for the summary line.
    pub monitors: usize,
    /// How many profiles are loaded.
    pub profiles: usize,
    /// True when the expected per-user startup command is actually registered.
    pub start_at_logon: bool,
}

/// The two combo entries, in the order the combo shows them.
pub fn left_click_items() -> [(&'static str, LeftClick); 2] {
    [
        ("Cycle profiles", LeftClick::Cycle),
        ("Open the profile flyout", LeftClick::Flyout),
    ]
}

/// The index of a behaviour in the combo.
pub fn left_click_index(value: LeftClick) -> usize {
    left_click_items()
        .iter()
        .position(|(_, item)| *item == value)
        .unwrap_or(0)
}

/// The behaviour at a combo index. An index outside the list keeps the cycle behaviour, which is the
/// safe default: a popup can never appear because of a stray index.
pub fn left_click_at(index: usize) -> LeftClick {
    left_click_items()
        .get(index)
        .map(|(_, value)| *value)
        .unwrap_or(LeftClick::Cycle)
}

/// The option name stays stable whether it is currently enabled or disabled.
pub fn startup_text(_registered: bool) -> String {
    String::from("Launch at Windows &startup")
}

/// The summary line under the controls.
pub fn summary_text(monitors: usize, profiles: usize) -> String {
    format!("{monitors} monitor(s) controlled, {profiles} profile(s) loaded")
}

// ---------------------------------------------------------------------------
// The dialog template
// ---------------------------------------------------------------------------

/// The dialog's own style bits, as one value so a test can assert what the window is.
pub fn dialog_style() -> u32 {
    // A framed, owned window with a close box and no maximise or minimise: the standard shape of a
    // settings dialog, and the reason the previous bare popup looked like nothing else on the system.
    DS_SETFONT | DS_MODALFRAME | WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN
}

/// One control in the template, before it is serialised.
struct Item {
    style: u32,
    id: i32,
    class: Class,
    text: String,
    /// Dialog units: x, y, width, height.
    rect: (i16, i16, i16, i16),
}

#[derive(Clone, Copy)]
enum Class {
    Button,
    Static,
    ComboBox,
}

impl Class {
    /// The predefined class atom the template uses (`0xFFFF`, ordinal).
    fn ordinal(self) -> u16 {
        match self {
            Class::Button => 0x0080,
            Class::Static => 0x0082,
            Class::ComboBox => 0x0085,
        }
    }
}

fn push_u16(out: &mut Vec<u16>, value: u16) {
    out.push(value);
}

fn push_u32(out: &mut Vec<u16>, value: u32) {
    out.push((value & 0xFFFF) as u16);
    out.push((value >> 16) as u16);
}

fn push_i16(out: &mut Vec<u16>, value: i16) {
    out.push(value as u16);
}

fn push_text(out: &mut Vec<u16>, text: &str) {
    out.extend(text.encode_utf16());
    out.push(0);
}

fn align_dword(out: &mut Vec<u16>) {
    if out.len() % 2 != 0 {
        out.push(0);
    }
}

/// The combo style, read from the template by the tests as well as used to build it.
fn combo_style() -> u32 {
    // Not editable: a drop-down list has no edit field at all. The previous build passed 0x0002 here
    // under a comment claiming this constant, which is the defect the test pins down.
    CBS_DROPDOWNLIST | CBS_NOINTEGRALHEIGHT | WS_VSCROLL | WS_TABSTOP | 0x0010 | 0x0200
}

/// The rows the template holds, in tab order.
fn items(snapshot: &Snapshot) -> Vec<Item> {
    vec![
        Item {
            style: SS_LEFT,
            id: 0,
            class: Class::Static,
            text: String::from("&Left click on the tray icon"),
            rect: (7, 6, 286, 9),
        },
        Item {
            style: combo_style(),
            id: COMBO,
            class: Class::ComboBox,
            text: String::new(),
            rect: (7, 17, 286, 64),
        },
        Item {
            style: BS_AUTOCHECKBOX | WS_TABSTOP,
            id: MONITOR_NAME_BOX,
            class: Class::Button,
            text: String::from("Always show &monitor name"),
            rect: (7, 38, 286, 10),
        },
        Item {
            style: BS_AUTOCHECKBOX | WS_TABSTOP,
            id: STARTUP_BOX,
            class: Class::Button,
            text: startup_text(snapshot.start_at_logon),
            rect: (7, 52, 286, 10),
        },
        Item {
            style: SS_LEFT,
            id: SUMMARY,
            class: Class::Static,
            text: summary_text(snapshot.monitors, snapshot.profiles),
            rect: (7, 72, 286, 9),
        },
        Item {
            style: BS_PUSHBUTTON | WS_TABSTOP,
            id: SELECT_MONITORS,
            class: Class::Button,
            text: String::from("&Select monitors..."),
            rect: (7, 86, 140, 18),
        },
        Item {
            style: BS_PUSHBUTTON | WS_TABSTOP,
            id: OPEN_PROFILES,
            class: Class::Button,
            text: String::from("Open profiles &directory"),
            rect: (153, 86, 140, 18),
        },
        Item {
            style: BS_PUSHBUTTON | WS_TABSTOP,
            id: RELOAD_PROFILES,
            class: Class::Button,
            text: String::from("&Reload profiles"),
            rect: (7, 108, 140, 18),
        },
        Item {
            style: BS_PUSHBUTTON | WS_TABSTOP,
            id: OPEN_REPOSITORY,
            class: Class::Button,
            text: String::from("Open re&pository"),
            rect: (153, 108, 140, 18),
        },
        Item {
            style: SS_LEFT,
            id: STATUS,
            class: Class::Static,
            text: String::new(),
            rect: (7, 131, 286, 18),
        },
        Item {
            style: BS_DEFPUSHBUTTON | WS_TABSTOP,
            id: CLOSE,
            class: Class::Button,
            text: String::from("&Close"),
            rect: (218, 154, 75, 18),
        },
    ]
}

/// Serialise a `DLGTEMPLATEEX` and its items exactly as `CreateDialogIndirectParamW` expects.
///
/// The extended form is used because its fields are unambiguous: a `WORD` dialog id would have been a
/// plausible reading of the plain `DLGTEMPLATE`, and a wrong width there silently invalidates the rest
/// of the record, so the dialog is created as nothing at all. That is exactly how this window failed
/// the first time, with `CreateDialogIndirectParamW` returning null and no reason.
///
/// Every item record must start on a `DWORD` boundary; `align_dword` runs before each one.
const DIALOG_WIDTH: i16 = 306;
const DIALOG_HEIGHT: i16 = 180;

fn build_template(snapshot: &Snapshot) -> Vec<u16> {
    let rows = items(snapshot);
    let mut out: Vec<u16> = Vec::new();
    // The extended form opens with its version and then its signature: `dlgVer` first, `signature`
    // second. Writing the signature first makes the loader read the words as a standard template,
    // whose first field would then be a 0xFFFF style, and it creates nothing at all.
    push_u16(&mut out, 0x0001); // dlgVer
    push_u16(&mut out, 0xFFFF); // signature
    push_u32(&mut out, 0); // no help id
    push_u32(&mut out, 0); // no extended style
    push_u32(&mut out, dialog_style());
    push_u16(&mut out, rows.len() as u16);
    push_i16(&mut out, 0); // x
    push_i16(&mut out, 0); // y
    push_i16(&mut out, DIALOG_WIDTH); // width, dialog units
    push_i16(&mut out, DIALOG_HEIGHT); // height
    push_u16(&mut out, 0); // no menu
    push_u16(&mut out, 0); // default window class
    push_text(&mut out, "broiler settings");
    // DS_SETFONT: point size, weight, italic, character set, then the typeface. `MS Shell Dlg` is the
    // shell's UI font alias, so the window follows the user's font and DPI.
    push_u16(&mut out, 9);
    push_u16(&mut out, 400); // FW_NORMAL
    // One word holds the two byte fields: italic 0, ANSI character set 0.
    push_u16(&mut out, 0);
    push_text(&mut out, "MS Shell Dlg");

    for row in rows {
        align_dword(&mut out);
        push_u32(&mut out, 0); // no help id
        push_u32(&mut out, 0); // no extended style
        // Every control in a dialog template carries WS_CHILD and WS_VISIBLE. A resource compiler adds
        // them; a hand-built template has to add them too, and without WS_CHILD the loader creates the
        // control as a top-level window, which leaves a dialog with an empty body.
        push_u32(&mut out, row.style | WS_CHILD | WS_VISIBLE);
        push_i16(&mut out, row.rect.0);
        push_i16(&mut out, row.rect.1);
        push_i16(&mut out, row.rect.2);
        push_i16(&mut out, row.rect.3);
        push_u32(&mut out, row.id as u32);
        push_u16(&mut out, 0xFFFF);
        push_u16(&mut out, row.class.ordinal());
        push_text(&mut out, &row.text);
        push_u16(&mut out, 0); // no creation data
    }
    align_dword(&mut out);
    out
}

// ---------------------------------------------------------------------------
// The running window
// ---------------------------------------------------------------------------

/// The open window.
pub struct Settings {
    window: HWND,
    combo: HWND,
    monitor_name: HWND,
    summary: HWND,
    user: *mut c_void,
    snapshot: fn(*mut c_void) -> Snapshot,
    apply: fn(*mut c_void, Action) -> bool,
    startup_apply: Option<fn(*mut c_void, bool) -> bool>,
}

impl Drop for Settings {
    fn drop(&mut self) {
        unsafe {
            if !self.window.is_null() && IsWindow(self.window) != 0 {
                DestroyWindow(self.window);
            }
            self.window = std::ptr::null_mut();
        }
    }
}

/// The dialog procedure. A dialog procedure returns `1` for a message it handled, unlike a window
/// procedure's `LRESULT`.
unsafe extern "system" fn settings_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    match message {
        0x002C => {
            let measure = &mut *(lparam as *mut windows_sys::Win32::UI::Controls::MEASUREITEMSTRUCT);
            if measure.CtlID == COMBO as u32 {
                measure.itemHeight = (24 * GetDpiForSystem().max(96) + 48) / 96;
                1
            } else { 0 }
        }
        0x002B => {
            let draw = &*(lparam as *const windows_sys::Win32::UI::Controls::DRAWITEMSTRUCT);
            if draw.CtlID == COMBO as u32 {
                super::widgets::draw_combo_item(draw);
                1
            } else { 0 }
        }
        0x0134 => theme::surface_brush(wparam as HDC) as isize,
        WM_ERASEBKGND => {
            let dc = wparam as HDC;
            let mut client: RECT = std::mem::zeroed();
            GetClientRect(window, &mut client);
            FillRect(dc, &client, theme::brush(dc, theme::WINDOW, theme::TEXT));
            1
        }
        WM_CTLCOLORDLG | WM_CTLCOLORBTN | WM_CTLCOLORSTATIC => {
            let dc = wparam as HDC;
            let control = lparam as HWND;
            let id = windows_sys::Win32::UI::WindowsAndMessaging::GetDlgCtrlID(control);
            if id == STATUS {
                theme::muted_brush(dc) as isize
            } else {
                theme::surface_brush(dc) as isize
            }
        }
        WM_INITDIALOG => {
            let settings = lparam as *const Settings as *mut Settings;
            SetWindowLongPtrW(window, GWLP_USERDATA, settings as isize);
            if settings.is_null() {
                return 1;
            }
            // Nothing else happens here. The controls are found through `GetDlgItem` after the dialog
            // exists, so a checkbox set from this message would be set on a null handle and would show
            // as unchecked no matter what was stored. `Settings::open` fills them once they are known.
            1
        }
        WM_COMMAND => {
            let control = (wparam & 0xFFFF) as i32;
            let code = ((wparam >> 16) & 0xFFFF) as u16;
            let user = GetWindowLongPtrW(window, GWLP_USERDATA) as *const Settings as *mut Settings;
            let Some(settings) = user.as_ref() else {
                return 0;
            };
            match (control, code) {
                (COMBO, CBN_SELCHANGE) => {
                    let index = SendMessageW(settings.combo, CB_GETCURSEL, 0, 0) as usize;
                    let chosen = left_click_at(index);
                    if !settings.perform(Action::LeftClick(chosen)) {
                        // The write did not happen, so the combo must not claim it did.
                        let stored = (settings.snapshot)(settings.user).left_click;
                        SendMessageW(
                            settings.combo,
                            CB_SETCURSEL,
                            left_click_index(stored),
                            0,
                        );
                    }
                    1
                }
                (MONITOR_NAME_BOX, BN_CLICKED) => {
                    let checked = SendMessageW(settings.monitor_name, BM_GETCHECK, 0, 0) == 1;
                    if !settings.perform(Action::AlwaysShowMonitorName(checked)) {
                        let stored = (settings.snapshot)(settings.user).always_show_monitor_name;
                        SendMessageW(
                            settings.monitor_name,
                            BM_SETCHECK,
                            if stored { BST_CHECKED } else { BST_UNCHECKED },
                            0,
                        );
                    }
                    1
                }
                (STARTUP_BOX, BN_CLICKED) => {
                    if let Some(apply) = settings.startup_apply {
                        let checked = SendMessageW(GetDlgItem(window, STARTUP_BOX), BM_GETCHECK, 0, 0) == 1;
                        let accepted = apply(settings.user, checked);
                        let text = if accepted { "" } else { "Startup registration was not saved. The actual state is restored." };
                        SetWindowTextW(GetDlgItem(window, STATUS), to_wide(text).as_ptr());
                        settings.show_snapshot(&(settings.snapshot)(settings.user));
                    }
                    1
                }
                (SELECT_MONITORS, BN_CLICKED) => {
                    settings.perform(Action::SelectMonitors);
                    1
                }
                (OPEN_PROFILES, BN_CLICKED) => {
                    settings.perform(Action::OpenProfiles);
                    1
                }
                (RELOAD_PROFILES, BN_CLICKED) => {
                    settings.perform(Action::ReloadProfiles);
                    1
                }
                (OPEN_REPOSITORY, BN_CLICKED) => {
                    settings.perform(Action::OpenRepository);
                    1
                }
                // Escape arrives as IDCANCEL; the close box arrives through WM_CLOSE.
                (CLOSE, BN_CLICKED) => {
                    (settings.apply)(settings.user, Action::Close);
                    DestroyWindow(window);
                    1
                }
                _ => 0,
            }
        }
        WM_CLOSE => {
            let user = GetWindowLongPtrW(window, GWLP_USERDATA) as *const Settings as *mut Settings;
            if let Some(settings) = user.as_ref() {
                (settings.apply)(settings.user, Action::Close);
            }
            DestroyWindow(window);
            1
        }
        _ => 0,
    }
}

impl Settings {
    /// Create and show the dialog for `snapshot`.
    pub fn open(
        owner: HWND,
        snapshot: &Snapshot,
        user: *mut c_void,
        read: fn(*mut c_void) -> Snapshot,
        apply: fn(*mut c_void, Action) -> bool,
    ) -> Option<Box<Settings>> {
        unsafe {
            let template_words = build_template(snapshot);
            let mut state = Box::new(Settings {
                window: std::ptr::null_mut(),
                combo: std::ptr::null_mut(),
                monitor_name: std::ptr::null_mut(),
                summary: std::ptr::null_mut(),
                user,
                snapshot: read,
                apply,
                startup_apply: None,
            });

            // Deliberately unowned. An owned window inherits its owner's taskbar behaviour, and the
            // owner here is the tray's hidden tool window: the dialog then has no taskbar button, and
            // it is raised whenever the owner is brought forward, which is what a right click on the
            // icon does. A settings window is a normal window the user can find on the taskbar.
            let _ = owner;
            let window = CreateDialogIndirectParamW(
                GetModuleHandleW(std::ptr::null()),
                template_words.as_ptr() as *const DLGTEMPLATE,
                std::ptr::null_mut(),
                Some(settings_proc),
                &mut *state as *mut Settings as isize,
            );
            if window.is_null() {
                // The loader reports a rejected template only through a null handle, so the error code
                // is the one thing worth keeping.
                let error = windows_sys::Win32::Foundation::GetLastError();
                crate::log_error!("the dialog template was rejected, error {error}");
                return None;
            }
            state.window = window;
            state.combo = GetDlgItem(window, COMBO);
            state.monitor_name = GetDlgItem(window, MONITOR_NAME_BOX);
            state.summary = GetDlgItem(window, SUMMARY);
            theme::apply_window(window);
            for id in [COMBO, STARTUP_BOX, MONITOR_NAME_BOX, SELECT_MONITORS, OPEN_PROFILES,
                RELOAD_PROFILES, OPEN_REPOSITORY, CLOSE, SUMMARY, STATUS] {
                theme::apply_native_control(GetDlgItem(window, id));
                theme::apply_font(GetDlgItem(window, id));
            }
            // The combo's items exist for the life of the window; its selection and the checkbox state
            // are set from the stored settings now that every handle is real.
            for (index, (label, _)) in left_click_items().iter().enumerate() {
                let text = to_wide(label);
                SendMessageW(state.combo, CB_ADDSTRING, index, text.as_ptr() as isize);
            }
            EnableWindow(GetDlgItem(window, STARTUP_BOX), 0);
            state.set_snapshot(snapshot);
            if !cfg!(test) {
                SetFocus(state.combo);
            }

            let area = work_area_around_cursor().unwrap_or(RECT {
                left: 0,
                top: 0,
                right: GetSystemMetrics(SM_CXSCREEN),
                bottom: GetSystemMetrics(SM_CYSCREEN),
            });
            let mut bounds: RECT = std::mem::zeroed();
            GetWindowRect(window, &mut bounds);
            let width = bounds.right - bounds.left;
            let height = bounds.bottom - bounds.top;
            let x = area.left + ((area.right - area.left) - width) / 2;
            let y = area.top + ((area.bottom - area.top) - height) / 2;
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
                SetForegroundWindow(window);
            }
            Some(state)
        }
    }

    /// Show the state the coordinator actually holds, which may differ from what was clicked if the
    /// write failed.
    pub fn set_snapshot(&mut self, snapshot: &Snapshot) {
        self.show_snapshot(snapshot);
    }

    /// Install the owner's verified startup-registration operation, enabling the option.
    pub fn set_startup_handler(&mut self, apply: fn(*mut c_void, bool) -> bool) {
        self.startup_apply = Some(apply);
        unsafe { EnableWindow(GetDlgItem(self.window, STARTUP_BOX), 1); }
        self.show_snapshot(&(self.snapshot)(self.user));
    }

    fn perform(&self, action: Action) -> bool {
        let accepted = (self.apply)(self.user, action);
        let message = match (action, accepted) {
            (Action::LeftClick(_) | Action::AlwaysShowMonitorName(_), false) => "Setting was not saved. The previous value is restored.",
            (Action::SelectMonitors, false) => "Monitor selection was not saved. Try again.",
            (Action::OpenProfiles, false) => "Could not open the profiles directory. Try again.",
            (Action::ReloadProfiles, false) => "Profiles were not reloaded. The last good list is kept.",
            (Action::OpenRepository, false) => "Could not open the repository in your browser.",
            (Action::ReloadProfiles, true) => "Profiles reloaded.",
            _ => "",
        };
        unsafe { SetWindowTextW(GetDlgItem(self.window, STATUS), to_wide(message).as_ptr()); }
        self.show_snapshot(&(self.snapshot)(self.user));
        accepted
    }

    fn show_snapshot(&self, snapshot: &Snapshot) {
        if self.combo.is_null() {
            return;
        }
        unsafe {
            SendMessageW(GetDlgItem(self.window, STARTUP_BOX), BM_SETCHECK,
                if snapshot.start_at_logon { BST_CHECKED } else { BST_UNCHECKED }, 0);
            SendMessageW(
                self.combo,
                CB_SETCURSEL,
                left_click_index(snapshot.left_click),
                0,
            );
            if !self.monitor_name.is_null() {
                SendMessageW(
                    self.monitor_name,
                    BM_SETCHECK,
                    if snapshot.always_show_monitor_name {
                        BST_CHECKED
                    } else {
                        BST_UNCHECKED
                    },
                    0,
                );
            }
            if !self.summary.is_null() {
                let text = to_wide(&summary_text(snapshot.monitors, snapshot.profiles));
                SetWindowTextW(self.summary, text.as_ptr());
            }
        }
    }

    pub fn window_id(&self) -> isize {
        self.window as isize
    }

    pub fn is_open(&self) -> bool {
        !self.window.is_null() && unsafe { IsWindow(self.window) != 0 }
    }
}


unsafe fn work_area_around_cursor() -> Option<RECT> {
    let mut point = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
    windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut point);
    let monitor: HMONITOR = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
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

/// The system DPI, for a caller that needs to reason about the window's size.
pub fn current_dpi() -> u32 {
    unsafe { GetDpiForSystem().max(96) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_settings_uses_custom_chrome_and_preserves_close_action() {
        let settings = Settings::open(std::ptr::null_mut(), &snapshot(), std::ptr::null_mut(), read_fixture, reject_fixture).unwrap();
        unsafe {
            let mut outer: RECT = std::mem::zeroed();
            let mut client: RECT = std::mem::zeroed();
            GetWindowRect(settings.window, &mut outer);
            GetClientRect(settings.window, &mut client);
            assert_eq!(client.right, outer.right - outer.left, "stock nonclient frame must be removed");
            let close = GetDlgItem(settings.window, 0x7000);
            assert!(!close.is_null(), "custom caption must expose a native accessible Close button");
            assert_eq!(window_text(close), "Close window");
            SendMessageW(settings.window, WM_COMMAND, 0x7000, close as isize);
            assert_eq!(IsWindow(settings.window), 0);
        }
    }

    #[test]
    fn mouse_press_hides_focus_without_disabling_keyboard_cues() {
        let settings = Settings::open(std::ptr::null_mut(), &snapshot(), std::ptr::null_mut(), read_fixture, reject_fixture).unwrap();
        unsafe {
            let button = GetDlgItem(settings.window, RELOAD_PROFILES as i32);
            SendMessageW(settings.window, 0x0127, 2 | (1 << 16), 0); // UIS_CLEAR, UISF_HIDEFOCUS
            SendMessageW(button, 0x0201, 1, (8 << 16) | 8);
            assert_ne!(SendMessageW(button, 0x0129, 0, 0) & 1, 0, "pointer focus must not draw keyboard selection");
            SendMessageW(button, 0x0202, 0, (8 << 16) | 8);
            SendMessageW(settings.window, 0x0127, 2 | (3 << 16), 0);
            assert_eq!(SendMessageW(button, 0x0129, 0, 0) & 3, 0, "keyboard/Alt cues must remain available");
        }
    }

    #[test]
    fn native_settings_metadata() {
        crate::win::ui::init_dpi();
        let mut settings = Settings::open(std::ptr::null_mut(), &snapshot(), std::ptr::null_mut(), read_fixture, reject_fixture).unwrap();
        settings.set_startup_handler(|_, _| false);
        unsafe { crate::win::ui::emit_control_metadata("settings", settings.window); }
    }

    fn snapshot() -> Snapshot {
        Snapshot {
            left_click: LeftClick::Flyout,
            always_show_monitor_name: false,
            monitors: 1,
            profiles: 2,
            start_at_logon: false,
        }
    }

    #[test]
    fn the_closed_combo_does_not_reserve_its_drop_down_height() {
        let rows = items(&snapshot());
        let combo = rows.iter().find(|row| row.id == COMBO).unwrap();
        let next = rows.iter().find(|row| row.id == MONITOR_NAME_BOX).unwrap();
        assert!(next.rect.1 - combo.rect.1 <= 24,
            "closed combo must be followed by the preference, not its 64-DLU drop-down space");
    }

    fn read_fixture(_: *mut c_void) -> Snapshot { snapshot() }
    fn reject_fixture(_: *mut c_void, _: Action) -> bool { false }
    fn window_text(window: HWND) -> String {
        let mut text = [0u16; 1024];
        let length = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextW(window, text.as_mut_ptr(), text.len() as i32) };
        String::from_utf16_lossy(&text[..length.max(0) as usize])
    }

    #[test]
    fn native_amber_combo_keeps_items_and_keyboard_selection() {
        fn read(user: *mut c_void) -> Snapshot { unsafe { (*(user as *const Snapshot)).clone() } }
        fn apply(user: *mut c_void, action: Action) -> bool {
            if let Action::LeftClick(value) = action {
                unsafe { (*(user as *mut Snapshot)).left_click = value; }
                true
            } else { false }
        }
        let mut state = snapshot();
        let user = &mut state as *mut _ as *mut c_void;
        let settings = Settings::open(std::ptr::null_mut(), &state, user, read, apply).unwrap();
        unsafe {
            assert_eq!(SendMessageW(settings.combo, 0x0146, 0, 0), 2, "native item count");
            SetFocus(settings.combo);
            SendMessageW(settings.combo, 0x0100, 0x26, 0); // Up selects Cycle from Flyout.
            assert_eq!(SendMessageW(settings.combo, CB_GETCURSEL, 0, 0), 0);
            assert_eq!(state.left_click, LeftClick::Cycle);
            SendMessageW(settings.combo, 0x014F, 1, 0); // CB_SHOWDROPDOWN
            let mut info: windows_sys::Win32::UI::Controls::COMBOBOXINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of_val(&info) as u32;
            assert_ne!(windows_sys::Win32::UI::Controls::GetComboBoxInfo(settings.combo, &mut info), 0);
            crate::win::ui::emit_control_metadata("settings-combo-popup", info.hwndList);
            SendMessageW(settings.combo, 0x014F, 0, 0);
        }
    }

    #[test]
    fn refused_settings_actions_show_inline_failure_and_restore_effective_values() {
        let settings = Settings::open(std::ptr::null_mut(), &snapshot(), std::ptr::null_mut(), read_fixture, reject_fixture).unwrap();
        unsafe {
            SendMessageW(settings.combo, CB_SETCURSEL, 0, 0);
            SendMessageW(settings.window, WM_COMMAND, COMBO as usize | ((CBN_SELCHANGE as usize) << 16), 0);
            assert_eq!(SendMessageW(settings.combo, CB_GETCURSEL, 0, 0), 1);
            assert!(window_text(GetDlgItem(settings.window, 107)).contains("not saved"), "a failed save must explain the rollback");
            for command in [SELECT_MONITORS, OPEN_PROFILES, RELOAD_PROFILES, OPEN_REPOSITORY] {
                SendMessageW(settings.window, WM_COMMAND, command as usize, 0);
                assert!(!window_text(GetDlgItem(settings.window, 107)).is_empty(), "action {command} failed silently");
            }
        }
    }

    #[test]
    fn startup_checkbox_reflects_effective_registration() {
        let mut snapshot = snapshot();
        snapshot.start_at_logon = true;
        let settings = Settings::open(std::ptr::null_mut(), &snapshot, std::ptr::null_mut(), read_fixture, reject_fixture).unwrap();
        unsafe {
            assert_eq!(SendMessageW(GetDlgItem(settings.window, STARTUP_BOX), BM_GETCHECK, 0, 0), 1,
                "startup checkbox must reflect the actual registration snapshot");
        }
    }

    #[test]
    fn startup_handler_restores_verified_state_and_explains_rejection() {
        fn read(user: *mut c_void) -> Snapshot { unsafe { (*(user as *const Snapshot)).clone() } }
        fn save(user: *mut c_void, enabled: bool) -> bool {
            unsafe { (*(user as *mut Snapshot)).start_at_logon = enabled; }
            true
        }
        let mut stored = snapshot();
        let user = &mut stored as *mut _ as *mut c_void;
        let mut settings = Settings::open(std::ptr::null_mut(), &stored, user, read, reject_fixture).unwrap();
        settings.set_startup_handler(save);
        unsafe {
            let startup = GetDlgItem(settings.window, STARTUP_BOX);
            assert_ne!(windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(startup), 0);
            SendMessageW(startup, BM_SETCHECK, 1, 0);
            SendMessageW(settings.window, WM_COMMAND, STARTUP_BOX as usize, 0);
            assert!(stored.start_at_logon);
            assert_eq!(SendMessageW(startup, BM_GETCHECK, 0, 0), 1);
            settings.set_startup_handler(|_, _| false);
            SendMessageW(startup, BM_SETCHECK, 0, 0);
            SendMessageW(settings.window, WM_COMMAND, STARTUP_BOX as usize, 0);
            assert_eq!(SendMessageW(startup, BM_GETCHECK, 0, 0), 1);
            assert!(window_text(GetDlgItem(settings.window, STATUS)).contains("not saved"));
            crate::win::ui::emit_control_metadata("settings-startup-error", settings.window);
        }
    }

    #[test]
    fn native_tab_order_includes_every_enabled_action_in_both_directions() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetDlgCtrlID, GetNextDlgTabItem};
        let mut settings = Settings::open(std::ptr::null_mut(), &snapshot(), std::ptr::null_mut(), read_fixture, reject_fixture).unwrap();
        settings.set_startup_handler(|_, _| false);
        let ids = [COMBO, MONITOR_NAME_BOX, STARTUP_BOX, SELECT_MONITORS, OPEN_PROFILES, RELOAD_PROFILES, OPEN_REPOSITORY, CLOSE];
        unsafe {
            let mut current = std::ptr::null_mut();
            for id in ids {
                current = GetNextDlgTabItem(settings.window, current, 0);
                assert_eq!(GetDlgCtrlID(current), id);
            }
            for id in ids[..ids.len() - 1].iter().rev() {
                current = GetNextDlgTabItem(settings.window, current, 1);
                assert_eq!(GetDlgCtrlID(current), *id);
            }
            SendMessageW(settings.window, WM_COMMAND, CLOSE as usize, 0);
            assert!(!settings.is_open());
        }
    }

    #[test]
    fn the_window_is_a_framed_dialog_with_a_system_font() {
        let style = dialog_style();
        // A framed window with a title bar and a close box: this is what the previous bare popup lacked.
        assert_eq!(style & WS_CAPTION, WS_CAPTION);
        assert_eq!(style & WS_SYSMENU, WS_SYSMENU);
        assert_eq!(style & WS_POPUP, WS_POPUP);
        assert_eq!(style & DS_MODALFRAME, DS_MODALFRAME);
        // The dialog carries its own font, so it follows the user's UI font and DPI.
        assert_eq!(style & DS_SETFONT, DS_SETFONT);
        // No maximise or minimise box: a settings dialog is not a resizable document window.
        assert_eq!(style & 0x0001_0000, 0, "WS_MAXIMIZEBOX must not be set");
        assert_eq!(style & 0x0002_0000, 0, "WS_MINIMIZEBOX must not be set");
    }

    #[test]
    fn the_selector_is_a_dropdown_list_and_not_an_editable_field() {
        let style = combo_style();
        // The two low bits are the combo type: 1 simple, 2 drop-down, 3 drop-down list.
        assert_eq!(style & 0x0003, CBS_DROPDOWNLIST, "style was {style:#06X}");
        assert_ne!(style & 0x0003, CBS_DROPDOWN);
        assert_eq!(CBS_DROPDOWNLIST, CBS_DROPDOWN | 0x0001);
        assert_ne!(style & WS_TABSTOP, 0);
    }

    fn word32(words: &[u16], offset: usize) -> u32 {
        words[offset] as u32 | ((words[offset + 1] as u32) << 16)
    }

    /// Index of the word after the NUL that ends the string starting at `offset`.
    fn skip_string(words: &[u16], offset: usize) -> usize {
        let mut index = offset;
        while index < words.len() && words[index] != 0 {
            index += 1;
        }
        index + 1
    }

    #[test]
    fn the_template_is_the_shape_the_loader_expects() {
        let rows = items(&snapshot());
        let words = build_template(&snapshot());
        // Version, then signature, then help id, extended style and style, then the item count: a
        // loader that reads the header at the wrong offsets rejects the template and creates nothing.
        assert_eq!(&words[0..2], &[0x0001, 0xFFFF]);
        assert_eq!(word32(&words, 2), 0);
        assert_eq!(word32(&words, 4), 0);
        assert_eq!(word32(&words, 6), dialog_style());
        assert_eq!(words[8], rows.len() as u16);
        // The title and the font are present as NUL-terminated strings.
        let mut title: Vec<u16> = Vec::new();
        push_text(&mut title, "broiler settings");
        assert!(words.windows(title.len()).any(|window| window == title));
        let mut font: Vec<u16> = Vec::new();
        push_text(&mut font, "MS Shell Dlg");
        assert!(words.windows(font.len()).any(|window| window == font));
        // The whole template stays DWORD aligned, which the dialog manager requires of every record.
        assert_eq!(words.len() % 2, 0);
    }

    #[test]
    fn every_item_record_starts_on_a_dword_boundary() {
        // A misaligned record does not fail loudly: the loader reads a shifted class or id and creates
        // no dialog at all. Walking the items the way the loader does is the only way to see it.
        let words = build_template(&snapshot());
        let rows = items(&snapshot());
        // Header words: signature 2, help id 2, extended style 2, style 2, item count 1, rectangle 4,
        // menu 1, class 1, and then the title.
        let mut offset = skip_string(&words, 15);
        offset += 3; // point size, weight, and the italic/character-set word
        offset = skip_string(&words, offset); // typeface
        for (index, row) in rows.iter().enumerate() {
            // The loader aligns each record; a pad word appears exactly when the previous one ended odd.
            offset += offset % 2;
            assert_eq!(offset % 2, 0, "item {index} starts at word {offset}");
            assert_eq!(word32(&words, offset), 0, "item {index} help id");
            assert_eq!(word32(&words, offset + 2), 0, "item {index} extended style");
            assert_eq!(
                word32(&words, offset + 4),
                row.style | WS_CHILD | WS_VISIBLE,
                "item {index} style"
            );
            assert_eq!(
                word32(&words, offset + 10),
                row.id as u32,
                "item {index} id"
            );
            assert_eq!(words[offset + 12], 0xFFFF, "item {index} class atom");
            assert_eq!(words[offset + 13], row.class.ordinal(), "item {index} ordinal");
            offset = skip_string(&words, offset + 14) + 1; // text, then the creation-data word
        }
        // Nothing but the trailing alignment pad may follow the last record.
        assert!(words.len() - offset <= 1, "{offset} of {}", words.len());
    }

    #[test]
    fn the_rows_are_in_tab_order_and_include_every_action() {
        let rows = items(&snapshot());
        let ids: Vec<i32> = rows.iter().map(|row| row.id).collect();
        // The tab order the dialog walks: selector, name preference, startup, then the buttons.
        assert_eq!(
            ids,
            vec![
                0,
                COMBO,
                MONITOR_NAME_BOX,
                STARTUP_BOX,
                SUMMARY,
                SELECT_MONITORS,
                OPEN_PROFILES,
                RELOAD_PROFILES,
                OPEN_REPOSITORY,
                STATUS,
                CLOSE
            ]
        );
        // Close is the default button, so Enter closes and Escape (IDCANCEL) matches it.
        let close = rows.iter().find(|row| row.id == CLOSE).expect("close row");
        assert_eq!(close.style & BS_DEFPUSHBUTTON, BS_DEFPUSHBUTTON);
        assert_eq!(CLOSE, 2, "the close button must be IDCANCEL so Escape works");
    }

    #[test]
    fn every_control_is_reachable_from_the_keyboard() {
        // Static rows are labels; every interactive row carries WS_TABSTOP.
        for row in items(&snapshot()) {
            let interactive = !matches!(row.class, Class::Static);
            if interactive {
                assert_ne!(row.style & WS_TABSTOP, 0, "control {} is not tabbable", row.id);
            }
        }
    }

    #[test]
    fn the_combo_offers_both_behaviours_in_a_fixed_order() {
        let items = left_click_items();
        assert_eq!(items[0].1, LeftClick::Cycle);
        assert_eq!(items[1].1, LeftClick::Flyout);
        assert_eq!(left_click_index(LeftClick::Cycle), 0);
        assert_eq!(left_click_index(LeftClick::Flyout), 1);
        assert_eq!(left_click_at(0), LeftClick::Cycle);
        assert_eq!(left_click_at(1), LeftClick::Flyout);
        // A stray index must never open a popup.
        assert_eq!(left_click_at(99), LeftClick::Cycle);
    }

    #[test]
    fn startup_caption_names_the_option_not_build_capability() {
        assert_eq!(startup_text(false), "Launch at Windows &startup");
        assert_eq!(startup_text(true), startup_text(false));
    }

    #[test]
    fn the_summary_counts_what_the_instance_controls() {
        assert_eq!(
            summary_text(2, 3),
            "2 monitor(s) controlled, 3 profile(s) loaded"
        );
    }

    #[test]
    fn selector_rows_support_the_shared_amber_painter() {
        let style = combo_style();
        assert_ne!(style & 0x0010, 0, "CBS_OWNERDRAWFIXED must route both popup and field to the painter");
        assert_ne!(style & 0x0200, 0, "CBS_HASSTRINGS preserves accessible native item text");
    }

    #[test]
    fn the_dialog_scales_with_the_system_font_rather_than_a_pixel_grid() {
        // Sizes are in dialog units, so the layout follows the font and DPI instead of a fixed pixel
        // grid that would clip text on a scaled display.
        let rows = items(&snapshot());
        let width = rows
            .iter()
            .map(|row| row.rect.0 + row.rect.2)
            .max()
            .unwrap_or(0);
        assert!(width <= DIALOG_WIDTH, "a control is wider than the dialog: {width}");
        let height = rows
            .iter()
            .map(|row| row.rect.1 + row.rect.3)
            .max()
            .unwrap_or(0);
        assert!(height <= DIALOG_HEIGHT, "a control is taller than the dialog: {height}");
        // The combo template height includes its popup; only the closed field participates in layout.
        for (index, left) in rows.iter().enumerate() {
            for right in rows.iter().skip(index + 1) {
                let closed_height = |row: &Item| if row.id == COMBO { 14 } else { row.rect.3 };
                let overlap = left.rect.1 < right.rect.1 + closed_height(right)
                    && right.rect.1 < left.rect.1 + closed_height(left);
                let same_column = left.rect.0 == right.rect.0;
                assert!(!(overlap && same_column), "rows overlap at {}", left.rect.1);
            }
        }
    }

    #[test]
    fn the_current_dpi_is_sane() {
        assert!((96..=768).contains(&current_dpi()));
    }
}
