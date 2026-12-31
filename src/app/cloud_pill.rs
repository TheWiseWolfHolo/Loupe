// SPDX-License-Identifier: GPL-3.0-only
//! 云端任务实时进度与轻量状态胶囊（Claude Editorial 悬浮分层窗口，隐藏时 0% CPU）。
//!
//! 特点：
//! - 窗口样式：`WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`，
//!   绝不抢焦点，启用 `WDA_EXCLUDEFROMCAPTURE` 不被截进画面；
//! - 锚定在当前光标所在显示器工作区（`rcWork`）底部居中，高度 32px，10px 圆角；
//! - 加载态：暖陶土呼吸圆点（120ms 轻定时）+ 实时计时文本（如「云端 OCR 识别中… 2.4s」）+
//!   右侧无边框 `×` 取消按钮；点击 `×` 立即取消当前云端任务代次并销毁窗口；
//! - 提示态：复用同一胶囊短暂显示「云端 OCR 完成 · 已复制 N 字」或「剪贴板暂无可贴图内容」，
//!   一次性定时器到期后立即销毁窗口，待机零唤醒。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use tiny_skia::{LineCap, Paint, PathBuilder, Pixmap, Stroke, Transform};
use windows::Win32::Foundation::{COLORREF, GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW, HBITMAP, HDC,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, ReleaseDC,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::editor::Point as FPoint;
use crate::overlay::geometry::SelRect;
use crate::overlay::surface::{convert_rgba_to_bgra, create_dib_surface};
use crate::render::text as dwrite;
use crate::theme::Palette;

const WINDOW_CLASS: PCWSTR = w!("loupe.cloud_pill");
const TIMER_PULSE: usize = 0x7D01;
const TIMER_NOTICE: usize = 0x7D02;
const PULSE_INTERVAL_MS: u32 = 120;
const PILL_H: i32 = 32;
const PILL_RADIUS: f32 = 10.0;
const SHADOW_PAD: i32 = 8;
const BOTTOM_MARGIN: i32 = 28;

/// 当前存活的状态胶囊窗口句柄（0 = 未显示）。
static ACTIVE_HWND: AtomicUsize = AtomicUsize::new(0);
/// 当前胶囊是否处于云端任务加载态（用于避免普通空提示覆盖活跃进度条）。
static LOADING_ACTIVE: AtomicBool = AtomicBool::new(false);

/// 错误提示胶囊状态圆点色（暖暗红 #C84B3B）。
const ERROR_DOT: [u8; 4] = [200, 75, 59, 255];

/// 轻量提示语义色调。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeTone {
    Success,
    Neutral,
    Error,
}

/// 解析轻量提示胶囊对应的圆点色与描边色。
pub(crate) fn notice_colors(tone: NoticeTone, p: &Palette) -> ([u8; 4], [u8; 4]) {
    match tone {
        NoticeTone::Success => (p.success, p.success_border),
        NoticeTone::Neutral => (p.text_dim, p.border),
        NoticeTone::Error => (ERROR_DOT, p.error_border),
    }
}

/// 将多行或过长的错误/提示文本规整为单行并截断到指定字符数上限。
pub(crate) fn truncate_notice(text: &str, max_chars: usize) -> String {
    let single = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if max_chars == 0 || single.chars().count() <= max_chars {
        return single;
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    let prefix: String = single.chars().take(max_chars - 1).collect();
    format!("{}…", prefix.trim_end())
}

#[derive(Clone, Debug)]
enum PillMode {
    Loading {
        generation: u64,
        label: &'static str,
        started_at: Instant,
        tick: u32,
    },
    Notice {
        text: String,
        tone: NoticeTone,
        reveal: Option<std::path::PathBuf>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PillLayout {
    pub w: i32,
    pub h: i32,
    pub pill_w: i32,
    pub pill_h: i32,
    pub shadow_pad: i32,
    pub dot_center: (i32, i32),
    pub text_x: i32,
    pub close_rect: Option<SelRect>,
}

struct PillCtx {
    hwnd: HWND,
    palette: &'static Palette,
    scale: f32,
    mode: PillMode,
    layout: PillLayout,
    close_hover: bool,
    tracking_leave: bool,
    mem_dc: HDC,
    dib_bmp: HBITMAP,
    dib_bits: *mut u8,
}

impl Drop for PillCtx {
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

/// 当前是否正在显示云端任务进度胶囊。
pub fn is_loading() -> bool {
    LOADING_ACTIVE.load(Ordering::Acquire) && ACTIVE_HWND.load(Ordering::Acquire) != 0
}

/// 隐藏并销毁当前状态胶囊（无活跃胶囊时零开销返回）。
pub fn hide() {
    LOADING_ACTIVE.store(false, Ordering::Release);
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

/// 仅当当前胶囊正在显示指定任务代次 `generation` 时隐藏它，避免误关更新中的新任务胶囊。
pub fn hide_if_gen(generation: u64) {
    let raw = ACTIVE_HWND.load(Ordering::Acquire);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    let matches = unsafe {
        IsWindow(Some(hwnd)).as_bool()
            && ctx_from(hwnd)
                .is_some_and(|ctx| matches!(ctx.mode, PillMode::Loading { generation: cur, .. } if cur == generation))
    };
    if matches {
        hide();
    }
}

/// 显示持续更新的云端任务进度胶囊（带呼吸陶土点、实时耗时与 `×` 取消按钮）。
pub fn show_loading(owner: HWND, generation: u64, label: &'static str, palette: &'static Palette) {
    hide();
    let mode = PillMode::Loading {
        generation,
        label,
        started_at: Instant::now(),
        tick: 0,
    };
    spawn_pill(owner, mode, palette, None);
}

/// 在工作区底部居中短暂显示轻量提示胶囊（`duration_ms` 后自动销毁，0% CPU）。
/// 若当前已有云端任务正在加载且本次为普通提示（`NoticeTone::Neutral`），保持加载胶囊不被覆盖。
pub fn show_notice(owner: HWND, text: &str, tone: NoticeTone, duration_ms: u32, palette: &'static Palette) {
    if tone == NoticeTone::Neutral && is_loading() {
        return;
    }
    hide();
    let mode = PillMode::Notice {
        text: text.to_string(),
        tone,
        reveal: None,
    };
    spawn_pill(owner, mode, palette, Some(duration_ms.max(400)));
}

pub(super) fn show_saved(owner: HWND, path: std::path::PathBuf, palette: &'static Palette) {
    if is_loading() {
        return;
    }
    hide();
    let label = path.file_name().unwrap_or_default().to_string_lossy();
    let text = format!("已保存 {} · 点击定位", truncate_notice(&label, 36));
    spawn_pill(
        owner,
        PillMode::Notice {
            text,
            tone: NoticeTone::Success,
            reveal: Some(path),
        },
        palette,
        Some(2000),
    );
}

fn spawn_pill(owner: HWND, mode: PillMode, palette: &'static Palette, auto_dismiss_ms: Option<u32>) {
    let mut pt = POINT::default();
    let scale = if unsafe { GetCursorPos(&mut pt) }.is_ok() {
        crate::overlay::ui::Ui::dpi_scale_at_point((pt.x, pt.y))
    } else {
        let dpi = unsafe { GetDpiForWindow(owner) };
        if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
    };
    let is_load = matches!(mode, PillMode::Loading { .. });
    let measure_text = match &mode {
        PillMode::Loading { label, .. } => format_loading_text(label, Duration::from_millis(99_900)),
        PillMode::Notice { text, .. } => text.clone(),
    };
    let layout = compute_layout(&measure_text, is_load, scale);
    let work = cursor_work_area();
    let bottom_margin = (BOTTOM_MARGIN as f32 * scale).round() as i32;
    let (px, py) = pill_bottom_origin(work, layout.pill_w, layout.pill_h, bottom_margin);
    let win_x = px - layout.shadow_pad;
    let win_y = py - layout.shadow_pad;

    let Ok(hwnd) = create_window(owner, win_x, win_y, layout.w, layout.h) else {
        return;
    };
    let Ok((mem_dc, dib_bmp, dib_bits)) = create_dib_surface(layout.w as u32, layout.h as u32) else {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return;
    };

    let ctx = Box::new(PillCtx {
        hwnd,
        palette,
        scale,
        mode,
        layout,
        close_hover: false,
        tracking_leave: false,
        mem_dc,
        dib_bmp,
        dib_bits,
    });
    let raw = Box::into_raw(ctx);
    ACTIVE_HWND.store(hwnd.0 as usize, Ordering::Release);
    LOADING_ACTIVE.store(is_load, Ordering::Release);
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
        if is_load {
            let _ = SetTimer(Some(hwnd), TIMER_PULSE, PULSE_INTERVAL_MS, None);
        } else if let Some(ms) = auto_dismiss_ms {
            let _ = SetTimer(Some(hwnd), TIMER_NOTICE, ms, None);
        }
    }
}

/// 格式化加载胶囊文本，如 `"云端 OCR 识别中… 2.4s"`。
pub(crate) fn format_loading_text(label: &str, elapsed: Duration) -> String {
    let tenths = (elapsed.as_millis() / 100) as u64;
    let secs = tenths / 10;
    let frac = tenths % 10;
    format!("{label} {secs}.{frac}s")
}

/// 计算胶囊在显示器工作区 `work = (x, y, w, h)` 底部居中的可见左上角坐标。
pub(crate) fn pill_bottom_origin(
    work: (i32, i32, i32, i32),
    pill_w: i32,
    pill_h: i32,
    bottom_margin: i32,
) -> (i32, i32) {
    let (wx, wy, ww, wh) = work;
    let x = (wx + (ww - pill_w) / 2).clamp(wx + 8, (wx + ww - pill_w - 8).max(wx + 8));
    let y = (wy + wh - pill_h - bottom_margin).clamp(wy + 8, (wy + wh - pill_h - 8).max(wy + 8));
    (x, y)
}

/// 按文字宽度与缩放系数计算胶囊和内部控件布局（纯函数，便于单测和视觉导出）。
pub(crate) fn compute_layout(measure_text: &str, with_close: bool, scale: f32) -> PillLayout {
    let shadow_pad = (SHADOW_PAD as f32 * scale).ceil() as i32;
    let pill_h = (PILL_H as f32 * scale).round() as i32;
    let pad_left = (12.0 * scale).round() as i32;
    let dot_slot = (14.0 * scale).round() as i32;
    let gap_dot_text = (6.0 * scale).round() as i32;
    let spec = dwrite::FontSpec::ui_medium(12.5 * scale);
    let (tw, _) = dwrite::measure(measure_text, &spec);
    let text_w = tw.ceil() as i32;

    let close_btn = (22.0 * scale).round() as i32;
    let gap_text_close = (8.0 * scale).round() as i32;
    let pad_right = if with_close {
        (6.0 * scale).round() as i32
    } else {
        (13.0 * scale).round() as i32
    };

    let pill_w = if with_close {
        pad_left + dot_slot + gap_dot_text + text_w + gap_text_close + close_btn + pad_right
    } else {
        pad_left + dot_slot + gap_dot_text + text_w + pad_right
    };
    let dot_cx = shadow_pad + pad_left + dot_slot / 2;
    let dot_cy = shadow_pad + pill_h / 2;
    let text_x = shadow_pad + pad_left + dot_slot + gap_dot_text;
    let close_rect = with_close.then(|| SelRect {
        x: shadow_pad + pill_w - pad_right - close_btn,
        y: shadow_pad + (pill_h - close_btn) / 2,
        w: close_btn,
        h: close_btn,
    });

    PillLayout {
        w: pill_w + shadow_pad * 2,
        h: pill_h + shadow_pad * 2,
        pill_w,
        pill_h,
        shadow_pad,
        dot_center: (dot_cx, dot_cy),
        text_x,
        close_rect,
    }
}

/// 判断窗口客户区坐标 `(x, y)` 是否命中右侧 `×` 取消按钮。
pub(crate) fn hit_close_button(layout: &PillLayout, x: i32, y: i32) -> bool {
    layout
        .close_rect
        .is_some_and(|r| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h)
}

/// 渲染进度/提示胶囊整帧像素（纯函数，供运行时 `present` 与视觉回归单测共用）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_pill_pixmap(
    layout: &PillLayout,
    text: &str,
    dot_color: [u8; 4],
    pulse_phase: Option<f32>,
    border_color: [u8; 4],
    palette: &Palette,
    scale: f32,
    close_hover: bool,
) -> Option<Pixmap> {
    let mut pix = Pixmap::new(layout.w as u32, layout.h as u32)?;
    let sp = layout.shadow_pad;
    let radius = PILL_RADIUS * scale;

    // 柔和三层悬浮阴影 + Claude Editorial 胶囊本体（暖底 + 1px 描边 + 10px 圆角）
    crate::theme::chrome::draw_floating_surface(
        &mut pix,
        SelRect {
            x: sp,
            y: sp,
            w: layout.pill_w,
            h: layout.pill_h,
        },
        radius,
        [palette.bg[0], palette.bg[1], palette.bg[2], 252],
        Some(border_color),
        scale,
        crate::theme::chrome::ShadowStyle::Elevated,
    );

    // 左侧状态圆点（加载态叠加柔和呼吸光晕）
    let (dcx, dcy) = layout.dot_center;
    if let Some(phase) = pulse_phase {
        let wave = 0.5 + 0.5 * phase.sin();
        let halo_r = (5.2 + 1.8 * wave) * scale;
        let halo_alpha = (34.0 + 46.0 * wave).round().clamp(18.0, 90.0) as u8;
        draw_circle(
            &mut pix,
            dcx as f32,
            dcy as f32,
            halo_r,
            [dot_color[0], dot_color[1], dot_color[2], halo_alpha],
        );
        let core_r = (3.4 + 0.45 * wave) * scale;
        draw_circle(&mut pix, dcx as f32, dcy as f32, core_r, dot_color);
    } else {
        draw_circle(&mut pix, dcx as f32, dcy as f32, 3.6 * scale, dot_color);
    }

    // 正文（DirectWrite 清晰渲染）
    let spec = dwrite::FontSpec::ui_medium(12.5 * scale);
    let (_, th) = dwrite::measure(text, &spec);
    let ty = sp as f32 + (layout.pill_h as f32 - th) / 2.0 - 0.5 * scale;
    dwrite::draw(
        &mut pix,
        FPoint::new(layout.text_x as f32, ty),
        text,
        &spec,
        palette.text,
        Transform::identity(),
    );

    // 右侧无边框 `×` 取消图标按钮
    if let Some(cr) = layout.close_rect {
        if close_hover {
            let dark = palette.bg[0] < 128;
            crate::render::glass::render_glass_lens(
                &mut pix,
                cr,
                cr.h as f32 * 0.45,
                dark,
                scale,
                crate::render::glass::LensStyle::Hover,
            );
        }
        let icon_color = if close_hover { palette.text } else { palette.text_dim };
        let cx = cr.x as f32 + cr.w as f32 * 0.5;
        let cy = cr.y as f32 + cr.h as f32 * 0.5;
        let arm = 3.8 * scale;
        draw_close_icon(&mut pix, cx, cy, arm, 1.45 * scale, icon_color);
    }

    Some(pix)
}

fn draw_circle(pix: &mut Pixmap, cx: f32, cy: f32, r: f32, rgba: [u8; 4]) {
    let Some(path) = PathBuilder::from_circle(cx, cy, r) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]);
    paint.anti_alias = true;
    pix.fill_path(&path, &paint, tiny_skia::FillRule::Winding, Transform::identity(), None);
}

fn draw_close_icon(pix: &mut Pixmap, cx: f32, cy: f32, arm: f32, stroke_w: f32, rgba: [u8; 4]) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx - arm, cy - arm);
    pb.line_to(cx + arm, cy + arm);
    pb.move_to(cx + arm, cy - arm);
    pb.line_to(cx - arm, cy + arm);
    let Some(path) = pb.finish() else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]);
    paint.anti_alias = true;
    let stroke = Stroke {
        width: stroke_w,
        line_cap: LineCap::Round,
        ..Default::default()
    };
    pix.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

fn cursor_work_area() -> (i32, i32, i32, i32) {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            if !mon.0.is_null() {
                let mut info = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(mon, &mut info).as_bool() {
                    let r = info.rcWork;
                    return (r.left, r.top, (r.right - r.left).max(1), (r.bottom - r.top).max(1));
                }
            }
        }
        (
            0,
            0,
            GetSystemMetrics(SM_CXSCREEN).max(1),
            GetSystemMetrics(SM_CYSCREEN).max(1),
        )
    }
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
            return Err("进度胶囊窗口类注册失败".into());
        }
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            WINDOW_CLASS,
            w!("loupe.cloud_pill"),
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
        .map_err(|e| format!("创建进度胶囊窗口失败：{e}"))
    }
}

fn present(ctx: &PillCtx) {
    let p = ctx.palette;
    let (text, dot_color, pulse_phase, border_color) = match &ctx.mode {
        PillMode::Loading {
            label,
            started_at,
            tick,
            ..
        } => {
            let phase = (*tick as f32) * 0.42;
            (
                format_loading_text(label, started_at.elapsed()),
                p.accent,
                Some(phase),
                p.border,
            )
        }
        PillMode::Notice { text, tone, .. } => {
            let (dot, border) = notice_colors(*tone, p);
            (text.clone(), dot, None, border)
        }
    };
    let Some(pix) = render_pill_pixmap(
        &ctx.layout,
        &text,
        dot_color,
        pulse_phase,
        border_color,
        p,
        ctx.scale,
        ctx.close_hover,
    ) else {
        return;
    };

    convert_rgba_to_bgra(
        pix.data(),
        ctx.dib_bits as usize,
        ctx.layout.w,
        0,
        0,
        ctx.layout.w,
        ctx.layout.h,
        1,
    );
    unsafe {
        let hdc_screen = GetDC(None);
        if hdc_screen.0.is_null() {
            return;
        }
        let mut wr = RECT::default();
        let _ = GetWindowRect(ctx.hwnd, &mut wr);
        let pt = POINT { x: wr.left, y: wr.top };
        let size = SIZE {
            cx: ctx.layout.w,
            cy: ctx.layout.h,
        };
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
                let _ = KillTimer(Some(hwnd), TIMER_PULSE);
                let _ = KillTimer(Some(hwnd), TIMER_NOTICE);
                drop(Box::from_raw(ptr as *mut PillCtx));
            }
        }
        if ACTIVE_HWND
            .compare_exchange(hwnd.0 as usize, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            LOADING_ACTIVE.store(false, Ordering::Release);
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let Some(ctx) = ctx_from(hwnd) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    match msg {
        WM_TIMER if wparam.0 == TIMER_PULSE => {
            if let PillMode::Loading { generation, tick, .. } = &mut ctx.mode {
                if !crate::translate::is_active(*generation) {
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                    return LRESULT(0);
                }
                *tick = tick.wrapping_add(1);
                present(ctx);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_NOTICE => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_NOTICE);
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
            let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            let over_close = hit_close_button(&ctx.layout, x, y);
            if over_close != ctx.close_hover {
                ctx.close_hover = over_close;
                present(ctx);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            ctx.tracking_leave = false;
            if ctx.close_hover {
                ctx.close_hover = false;
                present(ctx);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let cursor_id = if ctx.close_hover || matches!(ctx.mode, PillMode::Notice { .. }) {
                IDC_HAND
            } else {
                IDC_ARROW
            };
            unsafe {
                if let Ok(h) = LoadCursorW(None, cursor_id) {
                    let _ = SetCursor(Some(h));
                }
            }
            LRESULT(1)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            match ctx.mode {
                PillMode::Loading { .. } => {
                    if hit_close_button(&ctx.layout, x, y) {
                        crate::translate::cancel_current();
                        unsafe {
                            let _ = DestroyWindow(hwnd);
                        }
                    }
                }
                PillMode::Notice { ref reveal, .. } => {
                    let file = reveal.clone();
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                    if let Some(path) = file {
                        crate::output::quick::reveal_in_explorer(&path);
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn ctx_from(hwnd: HWND) -> Option<&'static mut PillCtx> {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if ptr == 0 {
            None
        } else {
            Some(&mut *(ptr as *mut PillCtx))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{DARK, LIGHT};

    #[test]
    fn loading_text_formats_tenths_cleanly() {
        assert_eq!(
            format_loading_text("云端 OCR 识别中…", Duration::from_millis(0)),
            "云端 OCR 识别中… 0.0s"
        );
        assert_eq!(
            format_loading_text("云端 OCR 识别中…", Duration::from_millis(2450)),
            "云端 OCR 识别中… 2.4s"
        );
        assert_eq!(
            format_loading_text("正在看图直译…", Duration::from_millis(12_099)),
            "正在看图直译… 12.0s"
        );
    }

    #[test]
    fn bottom_origin_anchors_inside_work_area() {
        assert_eq!(pill_bottom_origin((0, 0, 1920, 1040), 220, 32, 28), (850, 980));
        assert_eq!(pill_bottom_origin((-1920, 0, 1920, 1040), 220, 32, 28), (-1070, 980));
        assert_eq!(pill_bottom_origin((0, 0, 180, 100), 240, 32, 28), (8, 40));
    }

    #[test]
    fn layout_includes_clickable_close_button_and_renders_valid_pixels() {
        let layout = compute_layout("云端 OCR 识别中… 99.9s", true, 1.0);
        assert_eq!(layout.pill_h, 32);
        let cr = layout.close_rect.expect("加载胶囊应包含右侧取消按钮");
        assert!(hit_close_button(&layout, cr.x + cr.w / 2, cr.y + cr.h / 2));
        assert!(!hit_close_button(&layout, layout.text_x, layout.dot_center.1));

        let pix = render_pill_pixmap(
            &layout,
            "云端 OCR 识别中… 2.4s",
            LIGHT.accent,
            Some(1.0),
            LIGHT.border,
            &LIGHT,
            1.0,
            false,
        )
        .expect("浅色进度胶囊渲染应成功");
        assert_eq!((pix.width(), pix.height()), (layout.w as u32, layout.h as u32));
        let center_idx = ((layout.h as usize / 2) * layout.w as usize + (layout.w as usize / 2)) * 4;
        assert!(pix.data()[center_idx + 3] > 200, "胶囊内部应为不透明背景");
    }

    #[test]
    fn error_notice_pill_renders_crimson_dot_and_truncates_long_text() {
        for palette in [&LIGHT, &DARK] {
            let (dot, border) = notice_colors(NoticeTone::Error, palette);
            assert_eq!(dot, [200, 75, 59, 255], "错误胶囊圆点应为暖暗红 #C84B3B");
            assert_eq!(border, palette.error_border, "错误胶囊描边应跟随主题错误边框色");

            let msg = "接口返回 HTTP 429：请求过于频繁，请稍后重试";
            let layout = compute_layout(msg, false, 1.0);
            assert!(layout.close_rect.is_none());
            let pix = render_pill_pixmap(&layout, msg, dot, None, border, palette, 1.0, false)
                .expect("错误提示胶囊渲染应成功");
            let (dx, dy) = layout.dot_center;
            let idx = (dy as usize * layout.w as usize + dx as usize) * 4;
            let px = &pix.data()[idx..idx + 4];
            assert!(
                px[0] > 180 && px[1] < 95 && px[2] < 80 && px[3] > 240,
                "圆点中心像素应呈暖暗红色：{px:?}"
            );
        }

        let multiline = "第一行错误说明\r\n   第二行补充细节\t以及多余空白";
        assert_eq!(
            truncate_notice(multiline, 90),
            "第一行错误说明 第二行补充细节 以及多余空白"
        );
        let long = "错误详情".repeat(40);
        let cut = truncate_notice(&long, 90);
        assert_eq!(cut.chars().count(), 90);
        assert!(cut.ends_with('…'));
    }

    /// 导出浅色 / 深色云端进度胶囊与完成、错误提示胶囊 PNG（用于视觉核验）。
    #[test]
    #[ignore]
    fn cloud_pill_visual_dump() {
        let out_dir = std::env::var_os("LOUPE_PILL_DUMP_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("loupe-visual-qa"));
        std::fs::create_dir_all(&out_dir).unwrap();

        let scale = 2.0f32;
        for (name, palette, bg_rgb) in [("light", &LIGHT, [242u8, 240, 235]), ("dark", &DARK, [24u8, 24, 23])] {
            let load_layout = compute_layout("云端 OCR 识别中… 99.9s", true, scale);
            let load_pill = render_pill_pixmap(
                &load_layout,
                "云端 OCR 识别中… 2.4s",
                palette.accent,
                Some(1.2),
                palette.border,
                palette,
                scale,
                false,
            )
            .unwrap();
            let load_hover = render_pill_pixmap(
                &load_layout,
                "正在看图直译… 4.8s",
                palette.accent,
                Some(2.6),
                palette.border,
                palette,
                scale,
                true,
            )
            .unwrap();
            let done_text = "云端 OCR 完成 · 已复制 1284 字";
            let done_layout = compute_layout(done_text, false, scale);
            let (done_dot, done_border) = notice_colors(NoticeTone::Success, palette);
            let done_pill = render_pill_pixmap(
                &done_layout,
                done_text,
                done_dot,
                None,
                done_border,
                palette,
                scale,
                false,
            )
            .unwrap();
            let empty_text = "Loupe 已在托盘运行";
            let empty_layout = compute_layout(empty_text, false, scale);
            let (neutral_dot, neutral_border) = notice_colors(NoticeTone::Neutral, palette);
            let empty_pill = render_pill_pixmap(
                &empty_layout,
                empty_text,
                neutral_dot,
                None,
                neutral_border,
                palette,
                scale,
                false,
            )
            .unwrap();
            let err_text = "接口返回 HTTP 429：请求过于频繁，请稍后重试";
            let err_layout = compute_layout(err_text, false, scale);
            let (err_dot, err_border) = notice_colors(NoticeTone::Error, palette);
            let err_pill =
                render_pill_pixmap(&err_layout, err_text, err_dot, None, err_border, palette, scale, false).unwrap();

            let pills = [&load_pill, &load_hover, &done_pill, &empty_pill, &err_pill];
            let pad = 36u32;
            let gap = 22u32;
            let canvas_w = pills.iter().map(|p| p.width()).max().unwrap() + pad * 2;
            let canvas_h = pills.iter().map(|p| p.height()).sum::<u32>() + gap * (pills.len() as u32 - 1) + pad * 2;
            let mut canvas = Pixmap::new(canvas_w, canvas_h).unwrap();
            canvas.fill(tiny_skia::Color::from_rgba8(bg_rgb[0], bg_rgb[1], bg_rgb[2], 255));

            let mut cy = pad as i32;
            for pill in pills {
                let cx = ((canvas_w - pill.width()) / 2) as i32;
                canvas.draw_pixmap(
                    cx,
                    cy,
                    pill.as_ref(),
                    &tiny_skia::PixmapPaint::default(),
                    Transform::identity(),
                    None,
                );
                cy += pill.height() as i32 + gap as i32;
            }
            canvas.save_png(out_dir.join(format!("cloud_pill_{name}.png"))).unwrap();
        }
    }
}
