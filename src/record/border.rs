// SPDX-License-Identifier: GPL-3.0-only
//! 录屏区域点击穿透边框窗口（`WDA_EXCLUDEFROMCAPTURE` + `LWA_COLORKEY`），
//! 按录制阶段切换暖陶土 / 暖琥珀 / 录制红描边，剪辑与编码期间隐藏并在重录时重新显现。

use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, GetDC, HBRUSH, InvalidateRect, ReleaseDC,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, GetClientRect, HWND_TOPMOST, IDC_ARROW, LWA_COLORKEY,
    LoadCursorW, RegisterClassW, SW_HIDE, SW_SHOWNA, SWP_SHOWWINDOW, SetLayeredWindowAttributes,
    SetWindowDisplayAffinity, SetWindowPos, ShowWindow, WDA_EXCLUDEFROMCAPTURE, WM_PAINT, WNDCLASSW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::overlay::ui::Ui;

const BORDER_CLASS: PCWSTR = w!("loupe.record.border");
/// 边框内部透明颜色键（极罕见 RGB(1,2,3)）。
const BORDER_KEY: COLORREF = COLORREF(0x0003_0201);

/// 录制中边框颜色（暖陶土红 #E04E39，COLORREF=0x00BBGGRR）。
pub const BORDER_REC_COLORREF: u32 = 0x0039_4EE0;
/// 暂停与 3 秒倒计时边框颜色（暖琥珀 #E8B14A）。
pub const BORDER_AMBER_COLORREF: u32 = 0x004A_B1E8;

static BORDER_EDGE_PX: AtomicI32 = AtomicI32::new(2);
static BORDER_COLOR_REF: AtomicU32 = AtomicU32::new(crate::theme::ACCENT_COLORREF);

/// 在屏幕 `(x, y, w, h)` 外侧创建点击穿透细边框窗口。
pub fn spawn_border(x: i32, y: i32, w: u32, h: u32, hinstance: HINSTANCE, ui: Ui) -> Option<HWND> {
    let edge = ui.px(2.0);
    BORDER_EDGE_PX.store(edge, Ordering::Relaxed);
    BORDER_COLOR_REF.store(crate::theme::ACCENT_COLORREF, Ordering::Relaxed);
    unsafe {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(border_wndproc),
            hInstance: hinstance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: BORDER_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
        let (bx, by) = (x - edge, y - edge);
        let (bw, bh) = (w as i32 + edge * 2, h as i32 + edge * 2);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            BORDER_CLASS,
            w!("录屏边框"),
            WS_POPUP,
            bx,
            by,
            bw,
            bh,
            None,
            None,
            Some(hinstance),
            None,
        )
        .ok()?;
        let _ = SetLayeredWindowAttributes(hwnd, BORDER_KEY, 255, LWA_COLORKEY);
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), bx, by, bw, bh, SWP_SHOWWINDOW);
        Some(hwnd)
    }
}

/// 更新边框颜色或隐藏边框；传入 `Some(color)` 时确保隐藏中的边框重新显示（支持重录）。
pub fn update_border_style(border_hwnd: Option<HWND>, color_ref: Option<u32>) {
    let Some(bhwnd) = border_hwnd else {
        return;
    };
    unsafe {
        match color_ref {
            Some(c) => {
                BORDER_COLOR_REF.store(c, Ordering::Relaxed);
                let _ = ShowWindow(bhwnd, SW_SHOWNA);
                let _ = InvalidateRect(Some(bhwnd), None, false);
            }
            None => {
                let _ = ShowWindow(bhwnd, SW_HIDE);
            }
        }
    }
}

unsafe extern "system" fn border_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            unsafe {
                let mut ps = Default::default();
                let _ = BeginPaint(hwnd, &mut ps);
                draw_border(hwnd);
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn draw_border(hwnd: HWND) {
    unsafe {
        let hdc = GetDC(Some(hwnd));
        if hdc.0.is_null() {
            return;
        }
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let key_brush = CreateSolidBrush(BORDER_KEY);
        let _ = FillRect(hdc, &rc, key_brush);
        let _ = DeleteObject(HBRUSH(key_brush.0).into());

        let edge = BORDER_EDGE_PX.load(Ordering::Relaxed);
        let border_brush = CreateSolidBrush(COLORREF(BORDER_COLOR_REF.load(Ordering::Relaxed)));
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        for strip in [
            RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: edge,
            },
            RECT {
                left: 0,
                top: h - edge,
                right: w,
                bottom: h,
            },
            RECT {
                left: 0,
                top: 0,
                right: edge,
                bottom: h,
            },
            RECT {
                left: w - edge,
                top: 0,
                right: w,
                bottom: h,
            },
        ] {
            let _ = FillRect(hdc, &strip, border_brush);
        }
        let _ = DeleteObject(HBRUSH(border_brush.0).into());
        let _ = ReleaseDC(Some(hwnd), hdc);
    }
}
