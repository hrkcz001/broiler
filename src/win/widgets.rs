//! Paveconel-style paint over native BUTTON behavior. Input and check state remain with User32.
use super::{theme, wide::to_wide};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, IsWindowEnabled, TrackMouseEvent, TRACKMOUSEEVENT, TME_LEAVE};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
const HOT_PROPERTY: &str = "Broiler.Amber.Hot";

pub unsafe fn install(hwnd: HWND) {
    let mut class = [0u16; 32];
    let length = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
    if String::from_utf16_lossy(&class[..length.max(0) as usize]).eq_ignore_ascii_case("button") {
        SetWindowSubclass(hwnd, Some(procedure), 1, 0);
    } else if String::from_utf16_lossy(&class[..length.max(0) as usize]).eq_ignore_ascii_case("combobox") {
        SetWindowSubclass(hwnd, Some(combo_procedure), 2, 0);
        let mut info: windows_sys::Win32::UI::Controls::COMBOBOXINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of_val(&info) as u32;
        if windows_sys::Win32::UI::Controls::GetComboBoxInfo(hwnd, &mut info) != 0 && !info.hwndList.is_null() {
            SetWindowSubclass(info.hwndList, Some(popup_procedure), 3, 0);
        }
    }
}

pub unsafe fn draw_combo_item(draw: &windows_sys::Win32::UI::Controls::DRAWITEMSTRUCT) {
    use windows_sys::Win32::UI::Controls::{ODS_SELECTED, ODS_DISABLED, ODS_FOCUS, ODS_NOFOCUSRECT};
    let dc = draw.hDC;
    let saved = SaveDC(dc);
    let selected = draw.itemState & ODS_SELECTED != 0;
    let disabled = draw.itemState & ODS_DISABLED != 0;
    let brush = theme::brush(dc, if selected { theme::BORDER } else { theme::SURFACE },
        if disabled { (137, 134, 127) } else { theme::TEXT });
    FillRect(dc, &draw.rcItem, brush);
    if draw.itemID != u32::MAX {
        let length = SendMessageW(draw.hwndItem, CB_GETLBTEXTLEN, draw.itemID as usize, 0);
        if (0..4096).contains(&length) {
            let mut text = vec![0u16; length as usize + 1];
            SendMessageW(draw.hwndItem, CB_GETLBTEXT, draw.itemID as usize, text.as_mut_ptr() as isize);
            SelectObject(dc, SendMessageW(draw.hwndItem, WM_GETFONT, 0, 0) as _);
            let mut rect = draw.rcItem;
            rect.left += 6;
            DrawTextW(dc, text.as_ptr(), length as i32, &mut rect, DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
        }
    }
    if draw.itemState & (ODS_FOCUS | ODS_NOFOCUSRECT) == ODS_FOCUS {
        let mut rect = draw.rcItem;
        InflateRect(&mut rect, -2, -2);
        SetDCBrushColor(dc, theme::colorref(theme::ACCENT));
        FrameRect(dc, &rect, brush);
    }
    RestoreDC(dc, saved);
}

unsafe fn paint_combo(hwnd: HWND, dc: HDC) {
    let saved = SaveDC(dc);
    let mut rect: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut rect);
    let brush = theme::surface_brush(dc);
    FillRect(dc, &rect, brush);
    SetDCBrushColor(dc, theme::colorref(theme::BORDER));
    FrameRect(dc, &rect, brush);
    let width = rect.bottom.max(20);
    let mut text_rect = rect;
    text_rect.left += 6;
    text_rect.right -= width;
    let mut text = vec![0u16; GetWindowTextLengthW(hwnd).max(0) as usize + 1];
    let count = GetWindowTextW(hwnd, text.as_mut_ptr(), text.len() as i32);
    SelectObject(dc, SendMessageW(hwnd, WM_GETFONT, 0, 0) as _);
    DrawTextW(dc, text.as_ptr(), count, &mut text_rect, DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
    let arrow = to_wide("v");
    let mut arrow_rect = RECT { left: rect.right-width, ..rect };
    DrawTextW(dc, arrow.as_ptr(), 1, &mut arrow_rect, DT_VCENTER | DT_SINGLELINE | DT_CENTER);
    if GetFocus() == hwnd && SendMessageW(hwnd, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS == 0 {
        InflateRect(&mut text_rect, -2, -2);
        SetDCBrushColor(dc, theme::colorref(theme::ACCENT));
        FrameRect(dc, &text_rect, brush);
    }
    RestoreDC(dc, saved);
}

unsafe extern "system" fn combo_procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM, id: usize, _: usize) -> LRESULT {
    match message {
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(hwnd, &mut ps);
            if !dc.is_null() { paint_combo(hwnd, dc); }
            EndPaint(hwnd, &ps);
            return 0;
        }
        WM_PRINTCLIENT => { paint_combo(hwnd, w as HDC); return 0; }
        WM_ERASEBKGND => return 1,
        WM_NCDESTROY => { RemoveWindowSubclass(hwnd, Some(combo_procedure), id); }
        _ => {}
    }
    let result = DefSubclassProc(hwnd, message, w, l);
    if matches!(message, WM_SETFOCUS | WM_KILLFOCUS | WM_UPDATEUISTATE | WM_ENABLE | CB_SETCURSEL | WM_KEYDOWN | WM_KEYUP | WM_LBUTTONUP) {
        InvalidateRect(hwnd, std::ptr::null(), 0);
    }
    result
}

unsafe extern "system" fn popup_procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM, id: usize, _: usize) -> LRESULT {
    if message == WM_NCPAINT {
        let dc = GetWindowDC(hwnd);
        if !dc.is_null() {
            let mut rect: RECT = std::mem::zeroed();
            GetWindowRect(hwnd, &mut rect);
            rect.right -= rect.left;
            rect.bottom -= rect.top;
            rect.left = 0;
            rect.top = 0;
            let brush = theme::brush(dc, theme::BORDER, theme::TEXT);
            FrameRect(dc, &rect, brush);
            ReleaseDC(hwnd, dc);
        }
        return 0;
    }
    if message == WM_NCDESTROY { RemoveWindowSubclass(hwnd, Some(popup_procedure), id); }
    DefSubclassProc(hwnd, message, w, l)
}

unsafe fn paint(hwnd: HWND, dc: HDC) {
    let saved = SaveDC(dc);
    if saved == 0 { return; }
    let mut rect: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut rect);
    let dpi = GetDpiForWindow(hwnd).max(96);
    let scale = |v: i32| ((v as i64 * dpi as i64 + 48) / 96) as i32;
    let checkbox = GetWindowLongW(hwnd, GWL_STYLE) as u32 & 15 == BS_AUTOCHECKBOX as u32;
    let enabled = IsWindowEnabled(hwnd) != 0;
    let checked = checkbox && SendMessageW(hwnd, BM_GETCHECK, 0, 0) != 0;
    let pressed = SendMessageW(hwnd, BM_GETSTATE, 0, 0) as u32 & BST_PUSHED != 0;
    let hot = !GetPropW(hwnd, to_wide(HOT_PROPERTY).as_ptr()).is_null();
    let brush = GetStockObject(DC_BRUSH as i32) as HBRUSH;
    SetDCBrushColor(dc, theme::colorref(if checkbox || GetDlgCtrlID(hwnd) == super::chrome::CLOSE { theme::WINDOW } else if pressed { theme::BORDER } else { theme::SURFACE }));
    FillRect(dc, &rect, brush);
    let mut label_rect = rect;
    if checkbox {
        let size = scale(14);
        let mut square = RECT { left: 0, top: (rect.bottom-size)/2, right: size, bottom: (rect.bottom+size)/2 };
        SetDCBrushColor(dc, theme::colorref(if pressed { theme::BORDER } else { theme::SURFACE }));
        FillRect(dc, &square, brush);
        SetDCBrushColor(dc, theme::colorref(if enabled && (checked || hot) { theme::ACCENT } else { theme::TEXT_MUTED }));
        FrameRect(dc, &square, brush);
        if checked {
            InflateRect(&mut square, -scale(4), -scale(4));
            SetDCBrushColor(dc, theme::colorref(if enabled { theme::ACCENT } else { theme::TEXT_MUTED }));
            FillRect(dc, &square, brush);
        }
        label_rect.left = size + scale(8);
    } else if GetDlgCtrlID(hwnd) != super::chrome::CLOSE {
        SetDCBrushColor(dc, theme::colorref(if enabled && hot { theme::ACCENT } else { theme::BORDER }));
        FrameRect(dc, &rect, brush);
    }
    let mut text = vec![0u16; GetWindowTextLengthW(hwnd).max(0) as usize + 1];
    let length = GetWindowTextW(hwnd, text.as_mut_ptr(), text.len() as i32);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, theme::colorref(if enabled { theme::TEXT } else { (137, 134, 127) }));
    SelectObject(dc, SendMessageW(hwnd, WM_GETFONT, 0, 0) as _);
    let cues = SendMessageW(hwnd, WM_QUERYUISTATE, 0, 0) as u32;
    let flags = DT_VCENTER | DT_SINGLELINE | if checkbox { DT_LEFT } else { DT_CENTER }
        | if cues & UISF_HIDEACCEL != 0 { DT_HIDEPREFIX } else { 0 };
    if GetDlgCtrlID(hwnd) == super::chrome::CLOSE {
        let mut glyph = rect;
        InflateRect(&mut glyph, -scale(10), -scale(8));
        let pen = CreatePen(PS_SOLID, 1, theme::colorref(theme::ACCENT));
        let old = SelectObject(dc, pen);
        MoveToEx(dc, glyph.left, glyph.top, std::ptr::null_mut());
        LineTo(dc, glyph.right, glyph.bottom);
        MoveToEx(dc, glyph.right-1, glyph.top, std::ptr::null_mut());
        LineTo(dc, glyph.left-1, glyph.bottom);
        SelectObject(dc, old);
        DeleteObject(pen);
    } else {
        DrawTextW(dc, text.as_ptr(), length, &mut label_rect, flags);
    }
    if GetFocus() == hwnd && cues & UISF_HIDEFOCUS == 0 {
        let inset = if checkbox { 1 } else { 4 };
        InflateRect(&mut rect, -inset, -inset);
        SetDCBrushColor(dc, theme::colorref(theme::ACCENT));
        FrameRect(dc, &rect, brush);
    }
    RestoreDC(dc, saved);
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM, id: usize, _: usize) -> LRESULT {
    match message {
        WM_LBUTTONDOWN => {
            SendMessageW(GetParent(hwnd), WM_CHANGEUISTATE,
                UIS_SET as usize | ((UISF_HIDEFOCUS as usize) << 16), 0);
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(hwnd, &mut ps);
            if !dc.is_null() { paint(hwnd, dc); }
            EndPaint(hwnd, &ps);
            return 0;
        }
        WM_PRINTCLIENT => { paint(hwnd, w as HDC); return 0; }
        WM_ERASEBKGND => return 1,
        WM_MOUSEMOVE => {
            if GetPropW(hwnd, to_wide(HOT_PROPERTY).as_ptr()).is_null() {
                SetPropW(hwnd, to_wide(HOT_PROPERTY).as_ptr(), 1usize as _);
                let mut track = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                TrackMouseEvent(&mut track);
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
        }
        WM_MOUSELEAVE => { RemovePropW(hwnd, to_wide(HOT_PROPERTY).as_ptr()); InvalidateRect(hwnd, std::ptr::null(), 0); }
        WM_NCDESTROY => { RemovePropW(hwnd, to_wide(HOT_PROPERTY).as_ptr()); RemoveWindowSubclass(hwnd, Some(procedure), id); }
        _ => {}
    }
    let result = DefSubclassProc(hwnd, message, w, l);
    if matches!(message, WM_UPDATEUISTATE | WM_SETFOCUS | WM_KILLFOCUS | WM_ENABLE | BM_SETCHECK | BM_SETSTATE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_KEYDOWN | WM_KEYUP | WM_SETTEXT) {
        InvalidateRect(hwnd, std::ptr::null(), 0);
    }
    result
}
