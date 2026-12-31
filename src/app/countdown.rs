// SPDX-License-Identifier: GPL-3.0-only
//! 延时截图视觉倒计时胶囊（Claude Editorial 悬浮分层窗口，待机 0 轮询）。
//!
//! 特点：
//! - 窗口使用 `WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE`，
//!   不抢占目标程序焦点，便于用户悬停展开菜单或提示浮层；
//! - 启用 `WDA_EXCLUDEFROMCAPTURE`，绝不会被截进最终画面；
//! - 每秒刷新一次倒计时文本（3 -> 2 -> 1），点击胶囊或按 Esc 立即取消并销毁定时器，
//!   倒计时归零后立即销毁窗口并向主窗口投递 `WM_COUNTDOWN_FIRE`。

use std::sync::atomic::{AtomicUsize, Ordering};

use tiny_skia::Pixmap;
use windows::Win32::Foundation::{COLORREF, GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC, ReleaseDC,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_NOREPEAT, RegisterHotKey, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::editor::Point as FPoint;
use crate::overlay::geometry::SelRect;
use crate::overlay::shape::rounded_rect;
use crate::overlay::surface::{convert_rgba_to_bgra, create_dib_surface};
use crate::render::text as dwrite;
use crate::theme::Palette;

use super::WM_COUNTDOWN_FIRE;

const WINDOW_CLASS: PCWSTR = w!("loupe.countdown");
const TIMER_TICK: usize = 0x7C01;
const ID_ESC_HOTKEY: i32 = 0x7C02;
const PILL_H: i32 = 38;
const SHADOW_PAD: i32 = 8;
const TOP_MARGIN: i32 = 28;

/// 当前存活的倒计时窗口句柄（0 = 无活跃倒计时），用于重入覆盖与退出清理。
static ACTIVE_HWND: AtomicUsize = AtomicUsize::new(0);

struct CountdownCtx {
    owner: HWND,
    hwnd: HWND,
    palette: &'static Palette,
    scale: f32,
    remaining: u32,
    hover: bool,
    tracking_leave: bool,
    esc_registered: bool,
    w: i32,
    h: i32,
    pill_w: i32,
    pill_h: i32,
    shadow_pad: i32,
    mem_dc: HDC,
    dib_bmp: HBITMAP,
    dib_bits: *mut u8,
}

impl Drop for CountdownCtx {
    fn drop(&mut self) {
        unsafe {
            if !self.dib_bmp.0.is_null() {
                let _ = DeleteObject(self.dib_bmp.into());
            }
            if !self.mem_dc.0.is_null() {
                let _ = DeleteDC(self.mem_dc);
            }
        }
    }
}

/// 取消并销毁当前活跃的倒计时胶囊（无活跃倒计时时零开销返回）。
pub fn cancel_active() {
    let raw = ACTIVE_HWND.swap(0, Ordering::AcqRel);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    unsafe {
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
    }
}

/// 启动可视化倒计时胶囊；`secs == 0` 时直接投递截图消息。
pub fn start(owner: HWND, secs: u32, palette: &'static Palette) {
    cancel_active();
    if secs == 0 {
        unsafe {
            let _ = PostMessageW(Some(owner), WM_COUNTDOWN_FIRE, WPARAM(0), LPARAM(0));
        }
        return;
    }

    let dpi = unsafe { GetDpiForWindow(owner) };
    let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
    let shadow_pad = (SHADOW_PAD as f32 * scale).ceil() as i32;
    let pill_h = (PILL_H as f32 * scale).round() as i32;
    let pad_x = (16.0 * scale).round() as i32;
    let dot_space = (16.0 * scale).round() as i32;

    // 按初始数字量宽（两位数也留余量），倒计时期间窗口尺寸稳定不抖动
    let spec = dwrite::FontSpec::ui_medium(13.5 * scale);
    let sample = countdown_label(secs.max(9));
    let (tw, _) = dwrite::measure(&sample, &spec);
    let pill_w = pad_x * 2 + dot_space + tw.ceil() as i32 + (4.0 * scale).round() as i32;
    let w = pill_w + shadow_pad * 2;
    let h = pill_h + shadow_pad * 2;

    let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let top_margin = (TOP_MARGIN as f32 * scale).round() as i32;
    let (px, py) = pill_origin(screen_w, pill_w, top_margin);
    let win_x = px - shadow_pad;
    let win_y = py - shadow_pad;

    let Ok(hwnd) = create_window(owner, win_x, win_y, w, h) else {
        // 兜底：建窗失败时仍保证触发截图，不丢失操作
        unsafe {
            let _ = PostMessageW(Some(owner), WM_COUNTDOWN_FIRE, WPARAM(0), LPARAM(0));
        }
        return;
    };

    let Ok((mem_dc, dib_bmp, dib_bits)) = create_dib_surface(w as u32, h as u32) else {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return;
    };

    let esc_registered = unsafe { RegisterHotKey(Some(hwnd), ID_ESC_HOTKEY, MOD_NOREPEAT, 0x1B) }.is_ok();

    let ctx = Box::new(CountdownCtx {
        owner,
        hwnd,
        palette,
        scale,
        remaining: secs,
        hover: false,
        tracking_leave: false,
        esc_registered,
        w,
        h,
        pill_w,
        pill_h,
        shadow_pad,
        mem_dc,
        dib_bmp,
        dib_bits,
    });
    let raw = Box::into_raw(ctx);
    ACTIVE_HWND.store(hwnd.0 as usize, Ordering::Release);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        present(&*raw);
        let _ = SetTimer(Some(hwnd), TIMER_TICK, 1_000, None);
    }
}

/// 倒计时提示文案（纯函数，便于单测）。
pub(crate) fn countdown_label(remaining_secs: u32) -> String {
    format!("{remaining_secs} 秒后截图 · 点击或按 Esc 取消")
}

/// 主屏顶部居中放置坐标（返回可见胶囊左上角）。
pub(crate) fn pill_origin(screen_w: i32, pill_w: i32, top_margin: i32) -> (i32, i32) {
    (((screen_w - pill_w) / 2).max(8), top_margin.max(8))
}

/// 推进一秒：归零返回 `None`，否则返回剩余秒数。
pub(crate) fn next_tick(remaining: u32) -> Option<u32> {
    if remaining <= 1 { None } else { Some(remaining - 1) }
}

fn create_window(owner: HWND, x: i32, y: i32, w: i32, h: i32) -> Result<HWND, String> {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
            lpszClassName: WINDOW_CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 && GetLastError().0 != 1410 {
            return Err("倒计时窗口类注册失败".into());
        }
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE,
            WINDOW_CLASS,
            w!("loupe.countdown"),
            WS_POPUP,
            x,
            y,
            w,
            h,
            Some(owner),
            None,
            Some(hinst.into()),
            None,
        )
        .map_err(|e| format!("创建倒计时窗口失败：{e}"))
    }
}

fn present(ctx: &CountdownCtx) {
    let Some(mut pix) = Pixmap::new(ctx.w as u32, ctx.h as u32) else {
        return;
    };
    let p = ctx.palette;
    let s = ctx.scale;
    let sp = ctx.shadow_pad;
    let radius = ctx.pill_h as f32 * 0.5;
    let dark = p.bg[0] < 128;

    // 纯净无影液态玻璃倒计时胶囊（零脏灰外阴影）
    let pill_rect = SelRect {
        x: sp,
        y: sp,
        w: ctx.pill_w,
        h: ctx.pill_h,
    };
    crate::render::glass::render_glass_surface(
        &mut pix,
        pill_rect,
        radius,
        dark,
        s,
        crate::render::glass::GlassStyle::FloatingBar,
    );
    if ctx.hover {
        crate::render::glass::render_glass_lens(
            &mut pix,
            pill_rect,
            radius,
            dark,
            s,
            crate::render::glass::LensStyle::Hover,
        );
    }

    // 左侧陶土状态点
    let dot_d = (8.0 * s).round().max(6.0) as i32;
    let pad_x = (16.0 * s).round() as i32;
    let dot_x = sp + pad_x;
    let dot_y = sp + (ctx.pill_h - dot_d) / 2;
    rounded_rect(
        &mut pix,
        SelRect {
            x: dot_x,
            y: dot_y,
            w: dot_d,
            h: dot_d,
        },
        dot_d as f32 * 0.5,
        p.accent,
        None,
    );

    // 倒计时正文
    let text = countdown_label(ctx.remaining);
    let spec = dwrite::FontSpec::ui_medium(13.5 * s);
    let (_, th) = dwrite::measure(&text, &spec);
    let tx = (dot_x + dot_d) as f32 + 10.0 * s;
    let ty = sp as f32 + (ctx.pill_h as f32 - th) / 2.0;
    let fg = if ctx.hover { p.accent_text } else { p.text };
    dwrite::draw(
        &mut pix,
        FPoint::new(tx, ty),
        &text,
        &spec,
        fg,
        tiny_skia::Transform::identity(),
    );

    convert_rgba_to_bgra(pix.data(), ctx.dib_bits as usize, ctx.w, 0, 0, ctx.w, ctx.h, 1);
    unsafe {
        let hdc_screen = GetDC(None);
        if hdc_screen.0.is_null() {
            return;
        }
        let mut wr = RECT::default();
        let _ = GetWindowRect(ctx.hwnd, &mut wr);
        let pt = POINT { x: wr.left, y: wr.top };
        let size = SIZE { cx: ctx.w, cy: ctx.h };
        let pt_src = POINT::default();
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(
            ctx.hwnd,
            Some(hdc_screen),
            Some(&pt as *const POINT),
            Some(&size as *const SIZE),
            Some(ctx.mem_dc),
            Some(&pt_src as *const POINT),
            COLORREF(0),
            Some(&blend as *const BLENDFUNCTION),
            ULW_ALPHA,
        );
        let _ = ReleaseDC(None, hdc_screen);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    if msg == WM_NCDESTROY {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
        if ptr != 0 {
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let ctx = Box::from_raw(ptr as *mut CountdownCtx);
                let _ = KillTimer(Some(hwnd), TIMER_TICK);
                if ctx.esc_registered {
                    let _ = UnregisterHotKey(Some(hwnd), ID_ESC_HOTKEY);
                }
            }
        }
        let _ = ACTIVE_HWND.compare_exchange(hwnd.0 as usize, 0, Ordering::AcqRel, Ordering::Acquire);
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let Some(ctx) = ctx_from(hwnd) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    match msg {
        WM_TIMER if wparam.0 == TIMER_TICK => {
            if let Some(next) = next_tick(ctx.remaining) {
                ctx.remaining = next;
                present(ctx);
            } else {
                let owner = ctx.owner;
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_TICK);
                    let _ = DestroyWindow(hwnd);
                    let _ = PostMessageW(Some(owner), WM_COUNTDOWN_FIRE, WPARAM(0), LPARAM(0));
                }
            }
            LRESULT(0)
        }
        WM_HOTKEY if wparam.0 as i32 == ID_ESC_HOTKEY => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_KEYDOWN if wparam.0 as u32 == 0x1B => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_RBUTTONUP => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !ctx.tracking_leave {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe {
                    let _ = TrackMouseEvent(&mut tme);
                }
                ctx.tracking_leave = true;
            }
            if !ctx.hover {
                ctx.hover = true;
                present(ctx);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            ctx.tracking_leave = false;
            if ctx.hover {
                ctx.hover = false;
                present(ctx);
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn ctx_from(hwnd: HWND) -> Option<&'static mut CountdownCtx> {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if ptr == 0 {
            None
        } else {
            Some(&mut *(ptr as *mut CountdownCtx))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countdown_label_and_tick_progression() {
        assert_eq!(countdown_label(3), "3 秒后截图 · 点击或按 Esc 取消");
        assert_eq!(countdown_label(1), "1 秒后截图 · 点击或按 Esc 取消");
        assert_eq!(next_tick(5), Some(4));
        assert_eq!(next_tick(3), Some(2));
        assert_eq!(next_tick(2), Some(1));
        assert_eq!(next_tick(1), None);
        assert_eq!(next_tick(0), None);
    }

    #[test]
    fn pill_origin_centers_near_top_of_screen() {
        assert_eq!(pill_origin(1920, 300, 28), (810, 28));
        assert_eq!(pill_origin(200, 300, 4), (8, 8));
    }
}
