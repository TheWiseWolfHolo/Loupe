// SPDX-License-Identifier: GPL-3.0-only
//! 自定义区域与预设尺寸快捷截图浮窗（PixPin `Alt+1` 对应入口，Claude Editorial 自绘分层窗口）。
//!
//! 提供常用固定尺寸预设（500×500 / 480p / 720p / 1080p）与 3s / 5s 延时截图一键触发，
//! 支持切换输出去向（复制 / 贴图 / 编辑），窗口启用 `WDA_EXCLUDEFROMCAPTURE`，Esc 或点外部关闭。

use std::sync::atomic::{AtomicBool, Ordering};

use tiny_skia::{IntSize, Pixmap};
use windows::Win32::Foundation::{COLORREF, GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW, HBITMAP, HDC,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, ReleaseDC,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::editor::Point as FPoint;
use crate::overlay::geometry::{SelRect, in_rect};
use crate::overlay::shape::rounded_rect;
use crate::overlay::surface::{convert_rgba_to_bgra, create_dib_surface};
use crate::render::text as dwrite;
use crate::theme::Palette;

const WINDOW_CLASS: PCWSTR = w!("loupe.custom_shot");
const CARD_W: i32 = 348;
const CARD_H: i32 = 204;
const SHADOW_PAD: i32 = 8;
const CORNER: f32 = 12.0;

static POPUP_OPEN: AtomicBool = AtomicBool::new(false);

/// 固定尺寸预设的输出动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureMode {
    Copy,
    Pin,
    Edit,
}

impl CaptureMode {
    const ALL: [CaptureMode; 3] = [CaptureMode::Copy, CaptureMode::Pin, CaptureMode::Edit];

    fn title(self) -> &'static str {
        match self {
            CaptureMode::Copy => "复制",
            CaptureMode::Pin => "贴图",
            CaptureMode::Edit => "编辑",
        }
    }
}

/// 浮窗返回结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CustomShotChoice {
    Region { w: u32, h: u32, mode: CaptureMode },
    DelaySecs(u32),
}

#[derive(Clone, Copy)]
struct PresetSpec {
    label: &'static str,
    action: PresetAction,
}

#[derive(Clone, Copy)]
enum PresetAction {
    Size(u32, u32),
    Delay(u32),
}

const PRESETS: [PresetSpec; 6] = [
    PresetSpec {
        label: "500×500",
        action: PresetAction::Size(500, 500),
    },
    PresetSpec {
        label: "480p (640×480)",
        action: PresetAction::Size(640, 480),
    },
    PresetSpec {
        label: "720p (1280×720)",
        action: PresetAction::Size(1280, 720),
    },
    PresetSpec {
        label: "1080p (1920×1080)",
        action: PresetAction::Size(1920, 1080),
    },
    PresetSpec {
        label: "延时 3s",
        action: PresetAction::Delay(3),
    },
    PresetSpec {
        label: "延时 5s",
        action: PresetAction::Delay(5),
    },
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum HoverTarget {
    Mode(usize),
    Preset(usize),
}

struct PopupCtx {
    palette: &'static Palette,
    scale: f32,
    w: i32,
    h: i32,
    shadow_pad: i32,
    card_w: i32,
    card_h: i32,
    mode: CaptureMode,
    mode_rects: [SelRect; 3],
    preset_rects: [SelRect; 6],
    hover: Option<HoverTarget>,
    tracking_leave: bool,
    result: Option<CustomShotChoice>,
    hwnd: HWND,
    mem_dc: HDC,
    dib_bmp: HBITMAP,
    dib_bits: *mut u8,
}

impl Drop for PopupCtx {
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

/// 弹出自定义区域快捷菜单并阻塞至选择或取消。
pub fn popup(owner: HWND, palette: &'static Palette) -> Option<CustomShotChoice> {
    if POPUP_OPEN.swap(true, Ordering::AcqRel) {
        return None;
    }
    struct OpenGuard;
    impl Drop for OpenGuard {
        fn drop(&mut self) {
            POPUP_OPEN.store(false, Ordering::Release);
        }
    }
    let _guard = OpenGuard;

    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let work_bounds = cursor_monitor_work_rect(pt);
    let dpi = cursor_monitor_dpi(pt, owner);
    let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
    let shadow_pad = (SHADOW_PAD as f32 * scale).ceil() as i32;
    let card_w = (CARD_W as f32 * scale).round() as i32;
    let card_h = (CARD_H as f32 * scale).round() as i32;
    let w = card_w + shadow_pad * 2;
    let h = card_h + shadow_pad * 2;

    let (mode_rects, preset_rects) = compute_layout(shadow_pad, card_w, card_h, scale);
    let (win_x, win_y) = place_popup((pt.x, pt.y), (card_w, card_h), shadow_pad, work_bounds);

    let hwnd = create_window(owner, win_x, win_y, w, h).ok()?;
    let Ok((mem_dc, dib_bmp, dib_bits)) = create_dib_surface(w as u32, h as u32) else {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return None;
    };

    let ctx = PopupCtx {
        palette,
        scale,
        w,
        h,
        shadow_pad,
        card_w,
        card_h,
        mode: CaptureMode::Copy,
        mode_rects,
        preset_rects,
        hover: None,
        tracking_leave: false,
        result: None,
        hwnd,
        mem_dc,
        dib_bmp,
        dib_bits,
    };
    let raw = Box::into_raw(Box::new(ctx));
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        let _ = SetFocus(Some(hwnd));
        present(&*raw);
    }

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
        }
    }
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    }
    let ctx = unsafe { Box::from_raw(raw) };
    let result = ctx.result;
    unsafe {
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
    }
    result
}

/// 读取光标所在显示器的有效工作区 `(x, y, w, h)`，避免错位多屏下弹窗落进虚拟桌面空白空洞。
fn cursor_monitor_work_rect(pt: POINT) -> (i32, i32, i32, i32) {
    unsafe {
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !mon.0.is_null() && GetMonitorInfoW(mon, &mut info).as_bool() {
            let r = info.rcWork;
            return (r.left, r.top, (r.right - r.left).max(1), (r.bottom - r.top).max(1));
        }
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        )
    }
}

/// 读取光标所在显示器的有效 DPI，失败回退 owner 窗口 DPI 与 96。
fn cursor_monitor_dpi(pt: POINT, owner: HWND) -> u32 {
    unsafe {
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        if !mon.0.is_null() {
            let mut dx = 0u32;
            let mut dy = 0u32;
            if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx > 0 {
                return dx;
            }
        }
        let owner_dpi = GetDpiForWindow(owner);
        if owner_dpi > 0 { owner_dpi } else { 96 }
    }
}

/// 读取当前光标所在显示器的屏幕矩形 `(x, y, w, h)`，失败回退主屏尺寸。
pub fn cursor_monitor_rect() -> (i32, i32, i32, i32) {
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !mon.0.is_null() && GetMonitorInfoW(mon, &mut info).as_bool() {
            let r = info.rcMonitor;
            return (r.left, r.top, (r.right - r.left).max(1), (r.bottom - r.top).max(1));
        }
        (
            0,
            0,
            GetSystemMetrics(SM_CXSCREEN).max(1),
            GetSystemMetrics(SM_CYSCREEN).max(1),
        )
    }
}

/// 在目标显示器中心计算裁剪矩形，并夹回虚拟屏捕获边界，返回 `(screen_x, screen_y, local_x, local_y, crop_w, crop_h)`。
pub fn centered_crop_rect(
    monitor: (i32, i32, i32, i32),
    origin_x: i32,
    origin_y: i32,
    screen_w: u32,
    screen_h: u32,
    req_w: u32,
    req_h: u32,
) -> (i32, i32, u32, u32, u32, u32) {
    let cw = req_w.clamp(1, screen_w.max(1));
    let ch = req_h.clamp(1, screen_h.max(1));
    let (mx, my, mw, mh) = monitor;
    let raw_x = mx + (mw - cw as i32) / 2;
    let raw_y = my + (mh - ch as i32) / 2;
    let max_x = origin_x + screen_w as i32 - cw as i32;
    let max_y = origin_y + screen_h as i32 - ch as i32;
    let sx = raw_x.clamp(origin_x, max_x.max(origin_x));
    let sy = raw_y.clamp(origin_y, max_y.max(origin_y));
    let lx = (sx - origin_x).max(0) as u32;
    let ly = (sy - origin_y).max(0) as u32;
    (sx, sy, lx, ly, cw, ch)
}

/// 从整屏 RGBA 缓冲裁剪指定局部区域为 `Pixmap`。
pub fn crop_rgba(rgba: &[u8], src_w: u32, src_h: u32, x: u32, y: u32, w: u32, h: u32) -> Option<Pixmap> {
    if w == 0 || h == 0 || x.checked_add(w)? > src_w || y.checked_add(h)? > src_h {
        return None;
    }
    let expected = (src_w as usize).checked_mul(src_h as usize)?.checked_mul(4)?;
    if rgba.len() < expected {
        return None;
    }
    let size = IntSize::from_wh(w, h)?;
    let mut out = vec![0u8; w as usize * h as usize * 4];
    let src_stride = src_w as usize * 4;
    let dst_stride = w as usize * 4;
    for row in 0..h as usize {
        let s_off = (y as usize + row) * src_stride + x as usize * 4;
        let d_off = row * dst_stride;
        out[d_off..d_off + dst_stride].copy_from_slice(&rgba[s_off..s_off + dst_stride]);
    }
    Pixmap::from_vec(out, size)
}

fn compute_layout(sp: i32, card_w: i32, _card_h: i32, s: f32) -> ([SelRect; 3], [SelRect; 6]) {
    let pad = (16.0 * s).round() as i32;
    let header_y = sp + (14.0 * s).round() as i32;
    let seg_h = (26.0 * s).round() as i32;
    let seg_item_w = (44.0 * s).round() as i32;
    let seg_total_w = seg_item_w * 3;
    let seg_x0 = sp + card_w - pad - seg_total_w;

    let mut mode_rects = [SelRect { x: 0, y: 0, w: 0, h: 0 }; 3];
    for (i, r) in mode_rects.iter_mut().enumerate() {
        *r = SelRect {
            x: seg_x0 + i as i32 * seg_item_w,
            y: header_y,
            w: seg_item_w,
            h: seg_h,
        };
    }

    let grid_y0 = header_y + seg_h + (14.0 * s).round() as i32;
    let gap = (8.0 * s).round() as i32;
    let btn_w = (card_w - pad * 2 - gap) / 2;
    let btn_h = (38.0 * s).round() as i32;

    let mut preset_rects = [SelRect { x: 0, y: 0, w: 0, h: 0 }; 6];
    for (i, r) in preset_rects.iter_mut().enumerate() {
        let col = (i % 2) as i32;
        let row = (i / 2) as i32;
        *r = SelRect {
            x: sp + pad + col * (btn_w + gap),
            y: grid_y0 + row * (btn_h + gap),
            w: btn_w,
            h: btn_h,
        };
    }
    (mode_rects, preset_rects)
}

fn place_popup(pt: (i32, i32), card_size: (i32, i32), shadow_pad: i32, vscreen: (i32, i32, i32, i32)) -> (i32, i32) {
    let (vx, vy, vw, vh) = vscreen;
    let (cw, ch) = card_size;
    let margin = 8;
    let min_x = vx + margin;
    let max_x = (vx + vw - cw - margin).max(min_x);
    let min_y = vy + margin;
    let max_y = (vy + vh - ch - margin).max(min_y);
    let card_x = (pt.0 - cw / 2).clamp(min_x, max_x);
    let card_y = (pt.1 - ch / 2).clamp(min_y, max_y);
    (card_x - shadow_pad, card_y - shadow_pad)
}

fn create_window(owner: HWND, x: i32, y: i32, w: i32, h: i32) -> Result<HWND, String> {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: WINDOW_CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 && GetLastError().0 != 1410 {
            return Err("自定义截图窗口类注册失败".into());
        }
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            WINDOW_CLASS,
            w!("loupe.custom_shot"),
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
        .map_err(|e| format!("创建自定义截图窗口失败：{e}"))
    }
}

fn present(ctx: &PopupCtx) {
    let Some(mut pix) = Pixmap::new(ctx.w as u32, ctx.h as u32) else {
        return;
    };
    let p = ctx.palette;
    let s = ctx.scale;
    let sp = ctx.shadow_pad;
    let tr = tiny_skia::Transform::identity();

    // 1) 三层柔和阴影
    let shift_y = (2.0 * s).round() as i32;
    for (expand, alpha) in [(4.5, 10u8), (2.5, 18u8), (1.0, 28u8)] {
        let ex = (expand * s).round() as i32;
        rounded_rect(
            &mut pix,
            SelRect {
                x: sp - ex,
                y: sp - ex + shift_y,
                w: ctx.card_w + ex * 2,
                h: ctx.card_h + ex * 2,
            },
            (CORNER + expand) * s,
            [0, 0, 0, alpha],
            None,
        );
    }

    // 2) 主卡片
    rounded_rect(
        &mut pix,
        SelRect {
            x: sp,
            y: sp,
            w: ctx.card_w,
            h: ctx.card_h,
        },
        CORNER * s,
        [p.bg[0], p.bg[1], p.bg[2], 255],
        Some(p.border),
    );

    // 3) 标题 + 右侧输出模式分段控件
    let pad = (16.0 * s).round() as i32;
    let title_spec = dwrite::FontSpec::display(16.0 * s);
    let (_, th) = dwrite::measure("自定义截图", &title_spec);
    let seg_r0 = ctx.mode_rects[0];
    let ty = seg_r0.y as f32 + (seg_r0.h as f32 - th) / 2.0;
    dwrite::draw(
        &mut pix,
        FPoint::new((sp + pad) as f32, ty),
        "自定义截图",
        &title_spec,
        p.text,
        tr,
    );

    let seg_outer = SelRect {
        x: seg_r0.x - (2.0 * s).round() as i32,
        y: seg_r0.y - (2.0 * s).round() as i32,
        w: seg_r0.w * 3 + (4.0 * s).round() as i32,
        h: seg_r0.h + (4.0 * s).round() as i32,
    };
    rounded_rect(&mut pix, seg_outer, 8.0 * s, p.surface, Some(p.divider));

    let seg_spec = dwrite::FontSpec::ui_medium(12.0 * s);
    for (i, mode) in CaptureMode::ALL.iter().enumerate() {
        let r = ctx.mode_rects[i];
        let selected = ctx.mode == *mode;
        let hovered = ctx.hover == Some(HoverTarget::Mode(i));
        if selected {
            rounded_rect(&mut pix, r, 6.0 * s, p.accent_soft, Some(p.accent));
        } else if hovered {
            rounded_rect(&mut pix, r, 6.0 * s, p.row_hover, None);
        }
        let label = mode.title();
        let (lw, lh) = dwrite::measure(label, &seg_spec);
        let lx = r.x as f32 + (r.w as f32 - lw) / 2.0;
        let ly = r.y as f32 + (r.h as f32 - lh) / 2.0;
        let fg = if selected {
            p.accent_text
        } else if hovered {
            p.text
        } else {
            p.text_dim
        };
        dwrite::draw(&mut pix, FPoint::new(lx, ly), label, &seg_spec, fg, tr);
    }

    // 4) 2×3 预设按钮网格
    let btn_spec = dwrite::FontSpec::ui_medium(13.0 * s);
    for (i, preset) in PRESETS.iter().enumerate() {
        let r = ctx.preset_rects[i];
        let hovered = ctx.hover == Some(HoverTarget::Preset(i));
        let (fill, border, fg) = if hovered {
            (p.accent_soft, p.accent, p.accent_text)
        } else {
            (p.surface, p.border, p.text)
        };
        rounded_rect(&mut pix, r, 8.0 * s, fill, Some(border));
        let (lw, lh) = dwrite::measure(preset.label, &btn_spec);
        let lx = r.x as f32 + (r.w as f32 - lw) / 2.0;
        let ly = r.y as f32 + (r.h as f32 - lh) / 2.0;
        dwrite::draw(&mut pix, FPoint::new(lx, ly), preset.label, &btn_spec, fg, tr);
    }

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

impl PopupCtx {
    fn in_card(&self, x: i32, y: i32) -> bool {
        x >= self.shadow_pad
            && x < self.shadow_pad + self.card_w
            && y >= self.shadow_pad
            && y < self.shadow_pad + self.card_h
    }

    fn hit(&self, x: i32, y: i32) -> Option<HoverTarget> {
        if !self.in_card(x, y) {
            return None;
        }
        for (i, &r) in self.mode_rects.iter().enumerate() {
            if in_rect(r, x, y) {
                return Some(HoverTarget::Mode(i));
            }
        }
        for (i, &r) in self.preset_rects.iter().enumerate() {
            if in_rect(r, x, y) {
                return Some(HoverTarget::Preset(i));
            }
        }
        None
    }

    fn close(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    if msg == WM_DESTROY {
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            PostQuitMessage(0);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
    }
    let Some(ctx) = ctx_from(hwnd) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    let mouse = |lp: LPARAM| {
        (
            (lp.0 & 0xFFFF) as u16 as i16 as i32,
            ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32,
        )
    };
    match msg {
        WM_MOUSEMOVE => {
            if !ctx.tracking_leave {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                if unsafe { TrackMouseEvent(&mut tme) }.is_ok() {
                    ctx.tracking_leave = true;
                }
            }
            let (x, y) = mouse(lparam);
            let h = ctx.hit(x, y);
            if h != ctx.hover {
                ctx.hover = h;
                present(ctx);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            ctx.tracking_leave = false;
            if ctx.hover.is_some() {
                ctx.hover = None;
                present(ctx);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = mouse(lparam);
            if !ctx.in_card(x, y) {
                ctx.close();
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = mouse(lparam);
            match ctx.hit(x, y) {
                Some(HoverTarget::Mode(i)) => {
                    ctx.mode = CaptureMode::ALL[i];
                    present(ctx);
                }
                Some(HoverTarget::Preset(i)) => {
                    ctx.result = Some(match PRESETS[i].action {
                        PresetAction::Size(w, h) => CustomShotChoice::Region { w, h, mode: ctx.mode },
                        PresetAction::Delay(secs) => CustomShotChoice::DelaySecs(secs),
                    });
                    ctx.close();
                }
                None if !ctx.in_card(x, y) => ctx.close(),
                None => {}
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u32 == 0x1B {
                ctx.close();
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if wparam.0 as u16 == 0 {
                ctx.close();
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn ctx_from(hwnd: HWND) -> Option<&'static mut PopupCtx> {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if ptr == 0 {
            None
        } else {
            Some(&mut *(ptr as *mut PopupCtx))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centered_crop_rect_centers_on_monitor_and_clamps_to_screen() {
        // 1920x1080 单屏居中截取 1280x720
        assert_eq!(
            centered_crop_rect((0, 0, 1920, 1080), 0, 0, 1920, 1080, 1280, 720),
            (320, 180, 320, 180, 1280, 720)
        );
        // 副屏在左侧负坐标：本地偏移应正确平移
        assert_eq!(
            centered_crop_rect((-1920, 0, 1920, 1080), -1920, 0, 3840, 1080, 500, 500),
            (-1210, 290, 710, 290, 500, 500)
        );
        // 请求超过屏幕尺寸时自动钳制到捕获尺寸
        assert_eq!(
            centered_crop_rect((0, 0, 800, 600), 0, 0, 800, 600, 1920, 1080),
            (0, 0, 0, 0, 800, 600)
        );
    }

    #[test]
    fn crop_rgba_extracts_exact_subregion() {
        let mut src = vec![0u8; 4 * 4 * 4];
        for y in 0..4u32 {
            for x in 0..4u32 {
                let off = ((y * 4 + x) * 4) as usize;
                src[off] = (x * 10) as u8;
                src[off + 1] = (y * 10) as u8;
                src[off + 2] = 99;
                src[off + 3] = 255;
            }
        }
        let pm = crop_rgba(&src, 4, 4, 1, 2, 2, 2).expect("应成功裁剪");
        assert_eq!((pm.width(), pm.height()), (2, 2));
        // (1, 2) -> (10, 20, 99, 255), (2, 3) -> (20, 30, 99, 255)
        assert_eq!(&pm.data()[0..4], &[10, 20, 99, 255]);
        assert_eq!(&pm.data()[12..16], &[20, 30, 99, 255]);
        assert!(crop_rgba(&src, 4, 4, 3, 0, 2, 1).is_none());
    }

    #[test]
    fn layout_stays_inside_card_at_any_scale() {
        for s in [1.0f32, 1.25, 1.5, 2.0] {
            let sp = (SHADOW_PAD as f32 * s).ceil() as i32;
            let cw = (CARD_W as f32 * s).round() as i32;
            let ch = (CARD_H as f32 * s).round() as i32;
            let (modes, presets) = compute_layout(sp, cw, ch, s);
            for r in modes.iter().chain(presets.iter()) {
                assert!(r.x >= sp && r.x + r.w <= sp + cw, "@{s}x 越出卡片左右：{r:?}");
                assert!(r.y >= sp && r.y + r.h <= sp + ch, "@{s}x 越出卡片上下：{r:?}");
            }
        }
    }
}
