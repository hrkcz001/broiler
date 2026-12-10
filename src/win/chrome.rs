//! Custom fixed-dialog chrome with native drag, system-menu and accessible Close behavior.
use super::{theme, wide::to_wide};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
pub const CLOSE: i32 = 0x7000;
fn scale(value: i32, dpi: u32) -> i32 { ((value as i64 * dpi as i64 + 48) / 96) as i32 }

pub unsafe fn install(hwnd: HWND) {
    // Flyouts have no caption and must not acquire an artificial title strip.
    if GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_CAPTION != WS_CAPTION { return; }
    if !GetDlgItem(hwnd, CLOSE).is_null() { return; }
    let dpi = GetDpiForWindow(hwnd).max(96);
    let header = scale(40, dpi);
    let mut client: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut client);
    if SetWindowSubclass(hwnd, Some(procedure), 0x7000, 0) == 0 { return; }
    // Retain WS_SYSMENU/WS_CAPTION for system commands, but supply the entire client frame ourselves.
    SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, client.right, client.bottom + header,
        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
    let mut child = GetWindow(hwnd, GW_CHILD);
    while !child.is_null() {
        let mut rect: RECT = std::mem::zeroed();
        GetWindowRect(child, &mut rect);
        let mut origin = POINT { x: rect.left, y: rect.top };
        ScreenToClient(hwnd, &mut origin);
        SetWindowPos(child, std::ptr::null_mut(), origin.x, origin.y + header, 0, 0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        child = GetWindow(child, GW_HWNDNEXT);
    }
    let close = CreateWindowExW(0, to_wide("BUTTON").as_ptr(), to_wide("Close window").as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32,
        client.right-scale(40,dpi), scale(6,dpi), scale(32,dpi), scale(28,dpi),
        hwnd, CLOSE as usize as HMENU, std::ptr::null_mut(), std::ptr::null());
    if close.is_null() {
        // Keep keyboard/system close available even if this child could not be created.
        crate::log_error!("custom caption Close control could not be created");
    } else {
        theme::apply_font(close);
        theme::apply_native_control(close);
    }
    InvalidateRect(hwnd, std::ptr::null(), 1);
}

unsafe fn paint(hwnd: HWND, dc: HDC) {
    let saved = SaveDC(dc);
    if saved == 0 { return; }
    let dpi = GetDpiForWindow(hwnd).max(96);
    let mut rect: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut rect);
    let header = RECT { bottom: scale(40,dpi), ..rect };
    let brush = theme::brush(dc, theme::WINDOW, theme::TEXT);
    FillRect(dc, &header, brush);
    SetDCBrushColor(dc, theme::colorref(theme::BORDER));
    FrameRect(dc, &rect, brush);

    let mut title = vec![0u16; GetWindowTextLengthW(hwnd).max(0) as usize + 1];
    let count = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32);
    SelectObject(dc, theme::body_font(dpi) as _);
    let mut label = RECT { left: scale(12,dpi), top: 0, right: rect.right-scale(48,dpi), bottom: header.bottom };
    DrawTextW(dc, title.as_ptr(), count, &mut label, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
    RestoreDC(dc, saved);
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM, id: usize, _: usize) -> LRESULT {
    match message {
        WM_NCCALCSIZE => return 0,
        WM_NCPAINT => return 0,
        WM_NCACTIVATE => return 1,
        WM_NCHITTEST => {
            let mut point = POINT { x: (l as u32 & 0xffff) as i16 as i32, y: ((l as u32 >> 16) & 0xffff) as i16 as i32 };
            ScreenToClient(hwnd, &mut point);
            if point.y >= 0 && point.y < scale(40,GetDpiForWindow(hwnd).max(96)) {
                let child = ChildWindowFromPointEx(hwnd, point, CWP_SKIPINVISIBLE | CWP_SKIPDISABLED);
                return if child == hwnd || child.is_null() { HTCAPTION } else { HTCLIENT } as isize;
            }
            return HTCLIENT as isize;
        }
        WM_COMMAND if w as u16 as i32 == CLOSE => { SendMessageW(hwnd, WM_CLOSE, 0, 0); return 0; }
        WM_SIZE => {
            let mut rect: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut rect);
            let dpi = GetDpiForWindow(hwnd).max(96);
            let close = GetDlgItem(hwnd, CLOSE);
            if !close.is_null() {
                SetWindowPos(close, std::ptr::null_mut(), rect.right-scale(40,dpi), scale(6,dpi),
                    scale(32,dpi), scale(28,dpi), SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
        WM_NCDESTROY => { RemoveWindowSubclass(hwnd, Some(procedure), id); }
        _ => {}
    }
    let result = DefSubclassProc(hwnd, message, w, l);
    if matches!(message, WM_PAINT | WM_PRINTCLIENT) {
        let dc = if message == WM_PRINTCLIENT { w as HDC } else { GetDC(hwnd) };
        if !dc.is_null() {
            paint(hwnd, dc);
            if message != WM_PRINTCLIENT { ReleaseDC(hwnd, dc); }
        }
    }
    result
}
