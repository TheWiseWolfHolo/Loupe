// SPDX-License-Identifier: GPL-3.0-only
//! 实时窗口贴图（DWM Thumbnail 多实例）：
//! - 通过 `DwmRegisterThumbnail` 将目标窗口实时硬件合成到置顶悬浮窗（零轮询像素拷贝）；
//! - 支持拖拽移动、滚轮等比缩放、`Ctrl+滚轮` 透明度、`T` 置顶切换、`Esc`/`Ctrl+W` 关闭；
//! - 支持右键拖拽框选子区域 ROI（通过 `DWM_TNP_RECTSOURCE` 硬件裁切实时合成，可右键「恢复完整窗口」）；
//! - 仅在存在实时贴图时启 350ms 低频健康检查定时器，源窗口关闭后自动销毁、最小化时保留末帧暂停态；
//! - 右键菜单支持「转为图像贴图」（通过 `PrintWindow(PW_RENDERFULLCONTENT)` 抓帧并按当前 ROI 裁切转为静态贴图）。

use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tiny_skia::{IntSize, PathBuilder, Pixmap, Rect, Stroke, StrokeDash, Transform};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE, DWM_TNP_VISIBLE,
    DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, BeginPaint, CreateSolidBrush,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint, FrameRect, HDC, InvalidateRect, PAINTSTRUCT, SetDIBitsToDevice,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR, w};

use crate::app::popmenu::{self, Anchor, Item};
use crate::editor::Point;
use crate::overlay::geometry::SelRect;
use crate::overlay::shape::{paint_of, rounded_rect};
use crate::overlay::ui::Ui;
use crate::render::text::{self as dwrite, FontSpec};
use crate::settings::PinPosition;
use crate::theme::{ACCENT_RGB, Palette};

use super::dib::create_dib;
use super::place;
use super::scale;

const LIVE_CLASS: PCWSTR = w!("loupe.pin.live");
const LIVE_ROI_OVERLAY_CLASS: PCWSTR = w!("loupe.pin.live.roi");
/// 实时贴图源窗口存活与最小化状态检测定时器（350ms，仅实时贴图存活期间存在）。
const TIMER_LIVE_HEALTH: usize = 2001;
const HEALTH_CHECK_MS: u32 = 350;
/// 正常活跃态下每若干次检查刷新一次备用帧缓存（约 2.8s），供源窗口最小化时无闪烁保留画面。
const SNAPSHOT_REFRESH_TICKS: u8 = 8;
/// 非阻塞 DWM 刷新轻推消息（`WM_DWMCOMPOSITIONCHANGED`），促使空闲或被遮挡源窗口立即吐出新帧。
const WM_DWMCOMPOSITIONCHANGED_NUDGE: u32 = 0x031E;

/// 源窗口最小化暂停提示胶囊文案。
pub(super) const MINIMIZED_PAUSE_LABEL: &str = "源窗口已最小化 · 已暂停";
const MINIMIZED_PAUSE_LABEL_COMPACT: &str = "已最小化 · 已暂停";

const LIVE_ALPHA_MIN: u8 = 24;
const LIVE_ALPHA_STEP: i32 = 25;
const LIVE_MIN_SIDE: u32 = 64;
const LIVE_MAX_SIDE: u32 = 2560;
const LIVE_BORDER_PX: i32 = 1;
/// 右键拖动超过此阈值（像素）进入实时 ROI 框选，否则松开弹出右键菜单。
const LIVE_ROI_DRAG_THRESHOLD: i32 = 6;
/// 实时 ROI 框选在客户区的最小有效宽高（像素），过小视为误拖取消。
const LIVE_ROI_MIN_CLIENT_SIDE: i32 = 20;
/// 传给 `DWM_TNP_RECTSOURCE` 的源区域最小有效宽高（源窗口像素）。
const LIVE_ROI_MIN_SRC_SIDE: i32 = 16;
const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;

const IDM_LIVE_FREEZE: usize = 42001;
const IDM_LIVE_TOPMOST: usize = 42002;
const IDM_LIVE_CLOSE: usize = 42003;
const IDM_LIVE_RESET_ROI: usize = 42004;

/// 后台异步快照完成通知消息（避免 `PrintWindow` 阻塞主线程消息循环）。
const WM_LIVE_SNAPSHOT_READY: u32 = WM_APP + 0x41;
/// 快照连续失败（如目标为高权限 UIPI 窗口）时的最大退避间隔。
const SNAPSHOT_MAX_BACKOFF_SECS: u64 = 30;

#[link(name = "user32")]
unsafe extern "system" {
    fn PrintWindow(hwnd: HWND, hdc_blt: HDC, nflags: u32) -> i32;
    fn IsHungAppWindow(hwnd: HWND) -> BOOL;
}

/// 存活实时窗口贴图句柄列表（HWND 非 Send，存原生指针值）。
static LIVE_PINS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// 实时贴图单调实例代次，防止窗口销毁或 HWND 复用后迟到后台快照污染新窗口或永久驻留队列。
static NEXT_LIVE_GEN: AtomicU64 = AtomicU64::new(1);

struct LiveSnapshotResult {
    hwnd_raw: usize,
    live_gen: u64,
    roi_gen: u64,
    source_raw: usize,
    frame: Option<Pixmap>,
}

/// 后台异步抓取完成的备用帧队列。
static LIVE_SNAPSHOTS: Mutex<Vec<LiveSnapshotResult>> = Mutex::new(Vec::new());

fn live_pins() -> std::sync::MutexGuard<'static, Vec<usize>> {
    LIVE_PINS.lock().unwrap_or_else(|e| e.into_inner())
}

/// 源窗口最小化状态迁移结果（纯函数状态机，便于单测）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum LivePauseTransition {
    SteadyActive,
    EnteredMinimized,
    SteadyMinimized,
    RestoredFromMinimized,
}

/// 纯函数：根据上一拍状态与当前 `IsIconic(source)` 计算迁移结果。
pub(super) fn step_live_pause(was_minimized: bool, is_iconic: bool) -> LivePauseTransition {
    match (was_minimized, is_iconic) {
        (false, false) => LivePauseTransition::SteadyActive,
        (false, true) => LivePauseTransition::EnteredMinimized,
        (true, true) => LivePauseTransition::SteadyMinimized,
        (true, false) => LivePauseTransition::RestoredFromMinimized,
    }
}

struct LivePin {
    hwnd: HWND,
    source: HWND,
    thumb: isize,
    hinstance: HINSTANCE,
    src_w: u32,
    src_h: u32,
    /// 当前裁切的源窗口子区域（源窗口像素坐标 `[0..src_w, 0..src_h]`，`None` 表示完整窗口）。
    source_roi: Option<RECT>,
    /// 是否已向当前 `thumb` 下发过 `DWM_TNP_RECTSOURCE`（恢复完整窗口时需显式写回整窗矩形以清除 DWM 缓存）。
    thumb_has_source_rect: bool,
    /// 首次进入 ROI 裁切前的缩放倍率，用于「恢复完整窗口」时平滑还原窗口尺寸。
    pre_roi_scale: Option<f32>,
    scale: f32,
    alpha: u8,
    topmost: bool,
    source_minimized: bool,
    /// 最近一次在源窗口未最小化时抓取的有效画面（premultiplied RGBA，已按当前 ROI 裁切），最小化期间保留展示。
    last_frame: Option<Pixmap>,
    snapshot_ticks: u8,
    snapshot_in_flight: bool,
    /// 在途快照期间 ROI 或源状态发生变化，完成后立即补抓一次。
    snapshot_dirty: bool,
    snapshot_fail_streak: u8,
    snapshot_next_allowed: Option<Instant>,
    live_gen: u64,
    roi_gen: u64,
    alive: Arc<AtomicBool>,
    dragging: bool,
    drag_cursor: (i32, i32),
    win_origin: (i32, i32),
    /// 右键按下客户区起点（用于区分右键单击菜单与右键拖拽 ROI）。
    rbtn_down: Option<(i32, i32)>,
    /// 右键拖拽 ROI 当前客户区光标坐标。
    roi_drag_cur: (i32, i32),
    /// 是否已越过拖拽阈值进入 ROI 框选态。
    roi_dragging: bool,
    /// 拖拽 ROI 期间叠加于 DWM 缩略图之上的透明分层选框窗口（结束后立即销毁）。
    roi_overlay: HWND,
}

/// 拖拽 ROI 透明叠层窗口过程（纯显示窗口，全部消息转发 `DefWindowProcW`）。
unsafe extern "system" fn roi_overlay_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// 向源窗口投递非阻塞 `WM_DWMCOMPOSITIONCHANGED`（0x031E）刷新轻推，促使空闲或被遮挡窗口立即输出新 DWM 帧。
fn nudge_source_dwm_frame(source: HWND) {
    if !source.0.is_null() {
        unsafe {
            let _ = PostMessageW(Some(source), WM_DWMCOMPOSITIONCHANGED_NUDGE, WPARAM(0), LPARAM(0));
        }
    }
}

impl LivePin {
    fn topmost_hwnd(&self) -> HWND {
        if self.topmost { HWND_TOPMOST } else { HWND_NOTOPMOST }
    }

    fn current_source_rect(&self) -> RECT {
        effective_source_rect(self.source_roi, self.src_w, self.src_h)
    }

    fn current_source_size(&self) -> (u32, u32) {
        let rc = self.current_source_rect();
        ((rc.right - rc.left).max(1) as u32, (rc.bottom - rc.top).max(1) as u32)
    }

    fn sync_source_size(&mut self) -> bool {
        if self.thumb == 0 || self.source_minimized {
            return false;
        }
        if let Ok(sz) = unsafe { DwmQueryThumbnailSourceSize(self.thumb) }
            && sz.cx > 0
            && sz.cy > 0
        {
            let nw = sz.cx as u32;
            let nh = sz.cy as u32;
            if nw != self.src_w || nh != self.src_h {
                self.src_w = nw;
                self.src_h = nh;
                return true;
            }
        }
        false
    }

    fn update_thumbnail(&self) {
        if self.thumb == 0 {
            return;
        }
        let rect = unsafe {
            let mut r = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut r);
            r
        };
        let props = build_thumbnail_props(
            rect,
            self.src_w,
            self.src_h,
            self.source_roi,
            self.thumb_has_source_rect,
            self.source_minimized,
        );
        unsafe {
            let _ = DwmUpdateThumbnailProperties(self.thumb, &props);
        }
    }

    /// 抓取源窗口当前画面（straight RGBA）；若已设定 `source_roi`，精确裁切为对应子区域（裁切失败返回 None，绝不回退泄露整窗）。
    fn capture_cropped_frame(&self) -> Option<Pixmap> {
        let (straight, _) = capture_window_frame(self.source)?;
        match self.source_roi {
            Some(roi) => crop_rgba_roi(&straight, roi, self.src_w, self.src_h),
            None => Some(straight),
        }
    }

    /// 异步刷新保留帧（仅在源窗口未最小化、无在途抓帧且未处于失败退避期时启动后台线程，绝不阻塞主线程）。
    fn refresh_last_frame(&mut self) {
        if self.source_minimized
            || unsafe { IsIconic(self.source).as_bool() }
            || self.snapshot_next_allowed.is_some_and(|until| Instant::now() < until)
        {
            return;
        }
        if self.snapshot_in_flight {
            self.snapshot_dirty = true;
            return;
        }
        self.snapshot_in_flight = true;
        self.snapshot_dirty = false;
        let hwnd_raw = self.hwnd.0 as usize;
        let src_raw = self.source.0 as usize;
        let roi = self.source_roi;
        let src_w = self.src_w;
        let src_h = self.src_h;
        let live_gen = self.live_gen;
        let roi_gen = self.roi_gen;
        let alive = Arc::clone(&self.alive);
        std::thread::spawn(move || {
            if !alive.load(Ordering::Acquire) {
                return;
            }
            let source = HWND(src_raw as *mut _);
            let captured = capture_window_frame(source).and_then(|(straight, _)| {
                let cropped = match roi {
                    Some(r) => crop_rgba_roi(&straight, r, src_w, src_h)?,
                    None => straight,
                };
                let premul = scale::premultiply_rgba(cropped.data());
                let sz = IntSize::from_wh(cropped.width(), cropped.height())?;
                Pixmap::from_vec(premul, sz)
            });
            let posted = if let Ok(mut q) = LIVE_SNAPSHOTS.lock() {
                if !alive.load(Ordering::Acquire) {
                    false
                } else {
                    q.retain(|item| item.hwnd_raw != hwnd_raw);
                    q.push(LiveSnapshotResult {
                        hwnd_raw,
                        live_gen,
                        roi_gen,
                        source_raw: src_raw,
                        frame: captured,
                    });
                    true
                }
            } else {
                false
            };
            if posted {
                let sent = unsafe {
                    PostMessageW(
                        Some(HWND(hwnd_raw as *mut _)),
                        WM_LIVE_SNAPSHOT_READY,
                        WPARAM(0),
                        LPARAM(0),
                    )
                };
                if sent.is_err()
                    && let Ok(mut q) = LIVE_SNAPSHOTS.lock()
                {
                    q.retain(|item| !(item.hwnd_raw == hwnd_raw && item.live_gen == live_gen));
                }
            }
        });
    }

    fn on_snapshot_ready(&mut self) {
        self.snapshot_in_flight = false;
        let hwnd_raw = self.hwnd.0 as usize;
        let payload = LIVE_SNAPSHOTS.lock().ok().and_then(|mut q| {
            let idx = q.iter().position(|item| item.hwnd_raw == hwnd_raw)?;
            Some(q.swap_remove(idx))
        });
        if let Some(res) = payload
            && res.live_gen == self.live_gen
            && res.roi_gen == self.roi_gen
            && res.source_raw == self.source.0 as usize
        {
            match res.frame {
                Some(pm) => {
                    self.last_frame = Some(pm);
                    self.snapshot_fail_streak = 0;
                    self.snapshot_next_allowed = None;
                    if self.source_minimized {
                        unsafe {
                            let _ = InvalidateRect(Some(self.hwnd), None, false);
                        }
                    }
                }
                None => {
                    self.snapshot_fail_streak = self.snapshot_fail_streak.saturating_add(1).min(6);
                    let backoff_secs = (1u64 << self.snapshot_fail_streak).min(SNAPSHOT_MAX_BACKOFF_SECS);
                    self.snapshot_next_allowed = Some(Instant::now() + Duration::from_secs(backoff_secs));
                }
            }
        }
        if self.snapshot_dirty {
            self.snapshot_dirty = false;
            self.refresh_last_frame();
        }
    }

    fn on_health_tick(&mut self) -> bool {
        if !self.source_alive() {
            return false;
        }
        let is_iconic = unsafe { IsIconic(self.source).as_bool() };
        match step_live_pause(self.source_minimized, is_iconic) {
            LivePauseTransition::EnteredMinimized => {
                self.cancel_roi_drag();
                self.source_minimized = true;
                self.update_thumbnail();
                unsafe {
                    let _ = InvalidateRect(Some(self.hwnd), None, false);
                }
            }
            LivePauseTransition::RestoredFromMinimized => {
                self.source_minimized = false;
                self.snapshot_ticks = 0;
                nudge_source_dwm_frame(self.source);
                self.sync_source_size();
                self.update_thumbnail();
                unsafe {
                    let _ = InvalidateRect(Some(self.hwnd), None, false);
                }
                self.refresh_last_frame();
            }
            LivePauseTransition::SteadyActive => {
                if self.sync_source_size() && (self.source_roi.is_some() || self.thumb_has_source_rect) {
                    self.update_thumbnail();
                }
                self.snapshot_ticks = self.snapshot_ticks.saturating_add(1);
                if self.last_frame.is_none() || self.snapshot_ticks >= SNAPSHOT_REFRESH_TICKS {
                    self.snapshot_ticks = 0;
                    self.refresh_last_frame();
                }
            }
            LivePauseTransition::SteadyMinimized => {}
        }
        true
    }

    fn apply_alpha(&mut self, delta: i32) {
        self.alpha = step_live_alpha(self.alpha, delta);
        unsafe {
            let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), self.alpha, LWA_ALPHA);
        }
    }

    fn toggle_topmost(&mut self) {
        self.topmost = !self.topmost;
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(self.topmost_hwnd()),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    fn rescale(&mut self, factor: f32) {
        let (active_w, active_h) = self.current_source_size();
        let (nw, nh, next_scale) = compute_live_scaled_size(active_w, active_h, self.scale * factor);
        self.scale = next_scale;
        let rect = unsafe {
            let mut r = RECT::default();
            let _ = GetWindowRect(self.hwnd, &mut r);
            r
        };
        let cx = (rect.left + rect.right) / 2;
        let cy = (rect.top + rect.bottom) / 2;
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(self.topmost_hwnd()),
                cx - nw as i32 / 2,
                cy - nh as i32 / 2,
                nw as i32,
                nh as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        self.update_thumbnail();
    }

    fn apply_roi(&mut self, new_roi: RECT, drag_client_rect: RECT) {
        let Some(clamped) = clamp_source_roi(new_roi, self.src_w, self.src_h) else {
            return;
        };
        if self.source_roi.is_none() {
            self.pre_roi_scale = Some(self.scale);
        }
        let prev_roi = self.source_roi;
        self.source_roi = Some(clamped);
        self.roi_gen = self.roi_gen.wrapping_add(1);
        // ROI 变更后立即同步裁剪或清空旧整窗保留帧，防止最小化/转静图时露出当前选区之外的内容。
        self.last_frame = if prev_roi.is_none() {
            self.last_frame
                .as_ref()
                .and_then(|pm| crop_rgba_roi(pm, clamped, self.src_w, self.src_h))
        } else {
            None
        };
        self.thumb_has_source_rect = true;

        let roi_w = (clamped.right - clamped.left).max(1) as u32;
        let roi_h = (clamped.bottom - clamped.top).max(1) as u32;
        let (nw, nh, next_scale) = compute_live_scaled_size(roi_w, roi_h, self.scale);
        self.scale = next_scale;

        let win_rect = unsafe {
            let mut r = RECT::default();
            let _ = GetWindowRect(self.hwnd, &mut r);
            r
        };
        let sel_cx = win_rect.left + (drag_client_rect.left + drag_client_rect.right) / 2;
        let sel_cy = win_rect.top + (drag_client_rect.top + drag_client_rect.bottom) / 2;
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(self.topmost_hwnd()),
                sel_cx - nw as i32 / 2,
                sel_cy - nh as i32 / 2,
                nw as i32,
                nh as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        self.update_thumbnail();
        self.snapshot_ticks = 0;
        self.refresh_last_frame();
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn reset_roi(&mut self) {
        if self.source_roi.is_none() {
            return;
        }
        self.sync_source_size();
        self.source_roi = None;
        self.roi_gen = self.roi_gen.wrapping_add(1);
        self.last_frame = None;
        let restore_scale = self.pre_roi_scale.take().unwrap_or(self.scale);
        let (nw, nh, next_scale) = compute_live_scaled_size(self.src_w, self.src_h, restore_scale);
        self.scale = next_scale;

        let win_rect = unsafe {
            let mut r = RECT::default();
            let _ = GetWindowRect(self.hwnd, &mut r);
            r
        };
        let cx = (win_rect.left + win_rect.right) / 2;
        let cy = (win_rect.top + win_rect.bottom) / 2;
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(self.topmost_hwnd()),
                cx - nw as i32 / 2,
                cy - nh as i32 / 2,
                nw as i32,
                nh as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        self.update_thumbnail();
        self.snapshot_ticks = 0;
        self.refresh_last_frame();
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn ensure_roi_overlay(&mut self) -> Option<HWND> {
        if !self.roi_overlay.0.is_null() && unsafe { IsWindow(Some(self.roi_overlay)).as_bool() } {
            return Some(self.roi_overlay);
        }
        unsafe {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(roi_overlay_wndproc),
                hInstance: self.hinstance,
                lpszClassName: LIVE_ROI_OVERLAY_CLASS,
                ..Default::default()
            };
            if RegisterClassW(&wc) == 0 && windows::Win32::Foundation::GetLastError().0 != 1410 {
                return None;
            }
            let mut ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            if self.topmost {
                ex |= WS_EX_TOPMOST;
            }
            let hwnd = CreateWindowExW(
                ex,
                LIVE_ROI_OVERLAY_CLASS,
                w!("loupe.pin.live.roi"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                Some(self.hwnd),
                None,
                Some(self.hinstance),
                None,
            )
            .ok()?;
            self.roi_overlay = hwnd;
            Some(hwnd)
        }
    }

    fn update_roi_overlay(&mut self) {
        if !self.roi_dragging {
            self.destroy_roi_overlay();
            return;
        }
        let Some(start) = self.rbtn_down else {
            self.destroy_roi_overlay();
            return;
        };
        let (win_rect, client_rect) = unsafe {
            let mut wr = RECT::default();
            let mut cr = RECT::default();
            let _ = GetWindowRect(self.hwnd, &mut wr);
            let _ = GetClientRect(self.hwnd, &mut cr);
            (wr, cr)
        };
        let cw = (client_rect.right - client_rect.left).max(1) as u32;
        let ch = (client_rect.bottom - client_rect.top).max(1) as u32;
        let sel = normalize_client_drag_rect(start, self.roi_drag_cur, cw as i32, ch as i32);
        let Some(pm) = draw_live_roi_overlay_pixmap(cw, ch, sel) else {
            return;
        };
        let Some(overlay) = self.ensure_roi_overlay() else {
            return;
        };
        let bgra = scale::to_bgra_premul(&pm, 255);
        unsafe {
            let Ok((dc, bmp, bits)) = create_dib(cw, ch) else {
                return;
            };
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits, bgra.len());
            let ppt_dst = POINT {
                x: win_rect.left,
                y: win_rect.top,
            };
            let psize = SIZE {
                cx: cw as i32,
                cy: ch as i32,
            };
            let ppt_src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                overlay,
                Some(dc),
                Some(&ppt_dst),
                Some(&psize),
                Some(dc),
                Some(&ppt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            let _ = SetWindowPos(
                overlay,
                Some(self.topmost_hwnd()),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            let _ = DeleteDC(dc);
            let _ = DeleteObject(bmp.into());
        }
    }

    fn destroy_roi_overlay(&mut self) {
        if !self.roi_overlay.0.is_null() {
            let ov = std::mem::take(&mut self.roi_overlay);
            unsafe {
                let _ = DestroyWindow(ov);
            }
        }
    }

    fn cancel_roi_drag(&mut self) {
        self.rbtn_down = None;
        self.roi_dragging = false;
        self.destroy_roi_overlay();
    }

    fn source_alive(&self) -> bool {
        unsafe { !self.source.0.is_null() && IsWindow(Some(self.source)).as_bool() }
    }
}

/// 关闭全部实时窗口贴图。
pub(super) fn close_all() {
    for h in live_pins().clone() {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

/// 同步隐藏 / 恢复全部实时窗口贴图（配合 `toggle_hide_all`；隐藏时停掉 350ms 定时器，保证待机 0% CPU）。
pub(super) fn set_all_hidden(hide: bool) {
    for h in live_pins().clone() {
        let hwnd = HWND(h as *mut _);
        unsafe {
            if hide {
                let _ = KillTimer(Some(hwnd), TIMER_LIVE_HEALTH);
            }
            let _ = ShowWindow(hwnd, if hide { SW_HIDE } else { SW_SHOWNOACTIVATE });
            if !hide {
                let _ = SetTimer(Some(hwnd), TIMER_LIVE_HEALTH, HEALTH_CHECK_MS, None);
            }
        }
    }
}

/// 为指定目标窗口创建实时 DWM 缩略图悬浮贴图（支持多实例）。
pub fn create_live_window(source: HWND, hinstance: HINSTANCE) -> Result<HWND, String> {
    if source.0.is_null() || unsafe { !IsWindow(Some(source)).as_bool() } {
        return Err("目标窗口无效或已关闭".into());
    }
    if should_skip_hwnd(source) {
        return Err("不支持将桌面、任务栏或 Loupe 自身窗口设为实时贴图".into());
    }

    unsafe {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(live_wndproc),
            hInstance: hinstance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: LIVE_CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 && windows::Win32::Foundation::GetLastError().0 != 1410 {
            return Err("实时贴图窗口类注册失败".into());
        }

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            LIVE_CLASS,
            w!("loupe.pin.live"),
            WS_POPUP,
            0,
            0,
            320,
            240,
            None,
            None,
            Some(hinstance),
            None,
        )
        .map_err(|e| format!("创建实时贴图窗口失败：{e}"))?;

        let thumb = match DwmRegisterThumbnail(hwnd, source) {
            Ok(t) => t,
            Err(e) => {
                let _ = DestroyWindow(hwnd);
                return Err(format!("注册 DWM 实时缩略图失败：{e}"));
            }
        };
        nudge_source_dwm_frame(source);

        let src_size =
            DwmQueryThumbnailSourceSize(thumb).unwrap_or(windows::Win32::Foundation::SIZE { cx: 640, cy: 400 });
        let src_w = src_size.cx.max(1) as u32;
        let src_h = src_size.cy.max(1) as u32;
        let (init_w, init_h, init_scale) = compute_initial_live_size(src_w, src_h, 960, 640);
        let (px, py) = place::resolve(
            PinPosition::Center,
            None,
            (init_w as i32, init_h as i32),
            live_pins().len() as i32,
        );

        let initial_minimized = IsIconic(source).as_bool();
        let initial_frame = if initial_minimized {
            None
        } else {
            capture_window_frame(source).and_then(|(straight, _)| {
                let premul = scale::premultiply_rgba(straight.data());
                let sz = IntSize::from_wh(straight.width(), straight.height())?;
                Pixmap::from_vec(premul, sz)
            })
        };

        let live = LivePin {
            hwnd,
            source,
            thumb,
            hinstance,
            src_w,
            src_h,
            source_roi: None,
            thumb_has_source_rect: false,
            pre_roi_scale: None,
            scale: init_scale,
            alpha: 255,
            topmost: true,
            source_minimized: initial_minimized,
            last_frame: initial_frame,
            snapshot_ticks: 0,
            snapshot_in_flight: false,
            snapshot_dirty: false,
            snapshot_fail_streak: 0,
            snapshot_next_allowed: None,
            live_gen: NEXT_LIVE_GEN.fetch_add(1, Ordering::Relaxed),
            roi_gen: 0,
            alive: Arc::new(AtomicBool::new(true)),
            dragging: false,
            drag_cursor: (0, 0),
            win_origin: (px, py),
            rbtn_down: None,
            roi_drag_cur: (0, 0),
            roi_dragging: false,
            roi_overlay: HWND::default(),
        };
        let ptr = Box::into_raw(Box::new(live));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            px,
            py,
            init_w as i32,
            init_h as i32,
            SWP_SHOWWINDOW,
        );
        (&*ptr).update_thumbnail();
        let _ = SetTimer(Some(hwnd), TIMER_LIVE_HEALTH, HEALTH_CHECK_MS, None);
        live_pins().push(hwnd.0 as usize);
        Ok(hwnd)
    }
}

/// 实时贴图光标下的顶层窗口（自动跳过桌面、任务栏与 Loupe 自身窗口）。
#[allow(dead_code)]
pub fn pin_window_under_cursor(hinstance: HINSTANCE) -> Result<HWND, String> {
    let source = unsafe {
        let mut pt = POINT::default();
        GetCursorPos(&mut pt).map_err(|e| format!("获取光标坐标失败：{e}"))?;
        let hit = WindowFromPoint(pt);
        if hit.0.is_null() {
            return Err("光标下未找到可用窗口".into());
        }
        let root = GetAncestor(hit, GA_ROOT);
        if root.0.is_null() { hit } else { root }
    };
    create_live_window(source, hinstance)
}

/// 判断目标窗口是否应跳过（桌面 / 任务栏 / 本进程窗口）。
fn should_skip_hwnd(hwnd: HWND) -> bool {
    unsafe {
        let mut pid = 0u32;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == std::process::id() {
            return true;
        }
        let mut buf = [0u16; 128];
        let len = GetClassNameW(hwnd, &mut buf);
        if len > 0 {
            let cls = String::from_utf16_lossy(&buf[..len as usize]);
            if is_excluded_window_class(&cls) {
                return true;
            }
        }
        false
    }
}

/// 窗口类名过滤（纯函数，便于单测）：跳过桌面、任务栏与 Loupe 自身窗口类。
pub(super) fn is_excluded_window_class(class_name: &str) -> bool {
    if class_name.starts_with("loupe.") {
        return true;
    }
    matches!(
        class_name,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "DV2ControlHost"
            | "Windows.UI.Core.CoreWindow"
    )
}

/// 计算实时贴图初始尺寸：超过限额时等比缩小，保留宽高比。
pub(super) fn compute_initial_live_size(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32, f32) {
    let sw = src_w.max(1) as f32;
    let sh = src_h.max(1) as f32;
    let scale = (max_w as f32 / sw).min(max_h as f32 / sh).min(1.0);
    let w = (sw * scale).round().clamp(LIVE_MIN_SIDE as f32, max_w as f32) as u32;
    let h = (sh * scale).round().clamp(LIVE_MIN_SIDE as f32, max_h as f32) as u32;
    (w, h, scale)
}

/// 计算滚轮缩放后的目标尺寸与新倍率。
pub(super) fn compute_live_scaled_size(src_w: u32, src_h: u32, target_scale: f32) -> (u32, u32, f32) {
    let sw = src_w.max(1) as f32;
    let sh = src_h.max(1) as f32;
    let min_scale = (LIVE_MIN_SIDE as f32 / sw.min(sh)).max(0.15);
    let max_scale = (LIVE_MAX_SIDE as f32 / sw.max(sh)).min(4.0);
    let clamped = target_scale.clamp(min_scale.min(max_scale), max_scale);
    let w = (sw * clamped).round().clamp(LIVE_MIN_SIDE as f32, LIVE_MAX_SIDE as f32) as u32;
    let h = (sh * clamped).round().clamp(LIVE_MIN_SIDE as f32, LIVE_MAX_SIDE as f32) as u32;
    (w, h, clamped)
}

/// 步进实时贴图透明度并钳位至 `[LIVE_ALPHA_MIN, 255]`。
pub(super) fn step_live_alpha(current: u8, delta: i32) -> u8 {
    (current as i32 + delta).clamp(LIVE_ALPHA_MIN as i32, 255) as u8
}

/// 完整源窗口矩形 `[0..src_w, 0..src_h]`。
fn full_source_rect(src_w: u32, src_h: u32) -> RECT {
    RECT {
        left: 0,
        top: 0,
        right: src_w.max(1) as i32,
        bottom: src_h.max(1) as i32,
    }
}

/// 将源窗口子区域 ROI 归一化并钳位到 `[0..src_w, 0..src_h]`；若裁切后宽高任一小于 `16px` 则返回 `None`。
pub(super) fn clamp_source_roi(rc: RECT, src_w: u32, src_h: u32) -> Option<RECT> {
    let sw = src_w as i32;
    let sh = src_h as i32;
    if sw < LIVE_ROI_MIN_SRC_SIDE || sh < LIVE_ROI_MIN_SRC_SIDE {
        return None;
    }
    let left = rc.left.min(rc.right).clamp(0, sw);
    let right = rc.left.max(rc.right).clamp(0, sw);
    let top = rc.top.min(rc.bottom).clamp(0, sh);
    let bottom = rc.top.max(rc.bottom).clamp(0, sh);
    if right - left < LIVE_ROI_MIN_SRC_SIDE || bottom - top < LIVE_ROI_MIN_SRC_SIDE {
        return None;
    }
    Some(RECT {
        left,
        top,
        right,
        bottom,
    })
}

/// 计算当前生效的源窗口显示矩形（`source_roi` 有效时取钳位结果，否则回退完整源窗口）。
fn effective_source_rect(source_roi: Option<RECT>, src_w: u32, src_h: u32) -> RECT {
    source_roi
        .and_then(|rc| clamp_source_roi(rc, src_w, src_h))
        .unwrap_or_else(|| full_source_rect(src_w, src_h))
}

/// 构造 `DwmUpdateThumbnailProperties` 载荷（纯函数，便于单测验证 `DWM_TNP_RECTSOURCE` 标志与钳位）。
fn build_thumbnail_props(
    client_rect: RECT,
    src_w: u32,
    src_h: u32,
    source_roi: Option<RECT>,
    force_full_source_rect: bool,
    source_minimized: bool,
) -> DWM_THUMBNAIL_PROPERTIES {
    let dst = RECT {
        left: (client_rect.left + LIVE_BORDER_PX).min(client_rect.right),
        top: (client_rect.top + LIVE_BORDER_PX).min(client_rect.bottom),
        right: (client_rect.right - LIVE_BORDER_PX).max(client_rect.left),
        bottom: (client_rect.bottom - LIVE_BORDER_PX).max(client_rect.top),
    };
    let mut dw_flags = DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY;
    let mut rc_source = RECT::default();
    if let Some(clamped) = source_roi.and_then(|rc| clamp_source_roi(rc, src_w, src_h)) {
        dw_flags |= DWM_TNP_RECTSOURCE;
        rc_source = clamped;
    } else if force_full_source_rect {
        dw_flags |= DWM_TNP_RECTSOURCE;
        rc_source = full_source_rect(src_w, src_h);
    }
    DWM_THUMBNAIL_PROPERTIES {
        dwFlags: dw_flags,
        rcDestination: dst,
        rcSource: rc_source,
        opacity: 255,
        fVisible: BOOL(i32::from(!source_minimized)),
        fSourceClientAreaOnly: BOOL(0),
    }
}

/// 判断右键移动距离是否超过 ROI 框选启动阈值（6px）。
fn exceeds_roi_drag_threshold(start: (i32, i32), cur: (i32, i32)) -> bool {
    (cur.0 - start.0).abs() > LIVE_ROI_DRAG_THRESHOLD || (cur.1 - start.1).abs() > LIVE_ROI_DRAG_THRESHOLD
}

/// 将右键拖拽两点规范化并钳位到实时贴图内容区（扣除 1px 外框）内。
fn normalize_client_drag_rect(start: (i32, i32), end: (i32, i32), client_w: i32, client_h: i32) -> RECT {
    let min_x = LIVE_BORDER_PX.min(client_w.max(0));
    let min_y = LIVE_BORDER_PX.min(client_h.max(0));
    let max_x = (client_w - LIVE_BORDER_PX).max(min_x);
    let max_y = (client_h - LIVE_BORDER_PX).max(min_y);
    let x0 = start.0.min(end.0).clamp(min_x, max_x);
    let x1 = start.0.max(end.0).clamp(min_x, max_x);
    let y0 = start.1.min(end.1).clamp(min_y, max_y);
    let y1 = start.1.max(end.1).clamp(min_y, max_y);
    RECT {
        left: x0,
        top: y0,
        right: x1,
        bottom: y1,
    }
}

/// 纯函数：将实时贴图客户区拖拽矩形映射到当前可见源区域 `current_source` 内的子 ROI。
/// 支持对已裁切 ROI 的连续嵌套二次框选；客户区选区 `< 20x20` 或映射后源区域 `< 16x16` 时返回 `None`。
pub(super) fn client_rect_to_source_roi(
    start: (i32, i32),
    end: (i32, i32),
    client_w: i32,
    client_h: i32,
    current_source: RECT,
    src_w: u32,
    src_h: u32,
) -> Option<RECT> {
    let content_w = client_w - LIVE_BORDER_PX * 2;
    let content_h = client_h - LIVE_BORDER_PX * 2;
    if content_w <= 0 || content_h <= 0 {
        return None;
    }
    let sel = normalize_client_drag_rect(start, end, client_w, client_h);
    if sel.right - sel.left < LIVE_ROI_MIN_CLIENT_SIDE || sel.bottom - sel.top < LIVE_ROI_MIN_CLIENT_SIDE {
        return None;
    }
    let base = clamp_source_roi(current_source, src_w, src_h)?;
    let base_w = (base.right - base.left) as f64;
    let base_h = (base.bottom - base.top) as f64;
    let u0 = (sel.left - LIVE_BORDER_PX) as f64 / content_w as f64;
    let u1 = (sel.right - LIVE_BORDER_PX) as f64 / content_w as f64;
    let v0 = (sel.top - LIVE_BORDER_PX) as f64 / content_h as f64;
    let v1 = (sel.bottom - LIVE_BORDER_PX) as f64 / content_h as f64;
    let mapped = RECT {
        left: base.left + (u0 * base_w).round() as i32,
        top: base.top + (v0 * base_h).round() as i32,
        right: base.left + (u1 * base_w).round() as i32,
        bottom: base.top + (v1 * base_h).round() as i32,
    };
    clamp_source_roi(mapped, src_w, src_h)
}

/// 纯函数：按源窗口坐标 `roi` 从抓帧 `Pixmap`（RGBA）精确裁切出子区域图像。
/// 当抓帧分辨率与 `(src_w, src_h)` 一致时 1:1 像素对齐；若存在缩放差异则按比例映射并安全钳位。
pub(super) fn crop_rgba_roi(src: &Pixmap, roi: RECT, src_w: u32, src_h: u32) -> Option<Pixmap> {
    let pw = src.width();
    let ph = src.height();
    if pw == 0 || ph == 0 {
        return None;
    }
    let (l, r, t, b) = (
        roi.left.min(roi.right),
        roi.left.max(roi.right),
        roi.top.min(roi.bottom),
        roi.top.max(roi.bottom),
    );
    let (x0, x1, y0, y1) = if src_w == 0 || src_h == 0 || (pw == src_w && ph == src_h) {
        (
            l.clamp(0, pw as i32) as u32,
            r.clamp(0, pw as i32) as u32,
            t.clamp(0, ph as i32) as u32,
            b.clamp(0, ph as i32) as u32,
        )
    } else {
        let sx = pw as f64 / src_w as f64;
        let sy = ph as f64 / src_h as f64;
        (
            (l as f64 * sx).round().clamp(0.0, pw as f64) as u32,
            (r as f64 * sx).round().clamp(0.0, pw as f64) as u32,
            (t as f64 * sy).round().clamp(0.0, ph as f64) as u32,
            (b as f64 * sy).round().clamp(0.0, ph as f64) as u32,
        )
    };
    let cw = x1.saturating_sub(x0);
    let ch = y1.saturating_sub(y0);
    if cw == 0 || ch == 0 {
        return None;
    }
    let mut out = vec![0u8; (cw as usize) * (ch as usize) * 4];
    let sdata = src.data();
    let row_bytes = (cw as usize) * 4;
    for row in 0..ch as usize {
        let so = ((y0 as usize + row) * (pw as usize) + x0 as usize) * 4;
        let doff = row * row_bytes;
        out[doff..doff + row_bytes].copy_from_slice(&sdata[so..so + row_bytes]);
    }
    Pixmap::from_vec(out, IntSize::from_wh(cw, ch)?)
}

/// 纯函数：绘制右键拖拽 ROI 时的透明叠层（暖陶土半透明填充 + 利落虚线框 + 四角 L 形刻度）。
fn draw_live_roi_overlay_pixmap(w: u32, h: u32, sel: RECT) -> Option<Pixmap> {
    let mut pm = Pixmap::new(w.max(1), h.max(1))?;
    let x0 = sel.left.min(sel.right) as f32;
    let y0 = sel.top.min(sel.bottom) as f32;
    let x1 = sel.left.max(sel.right) as f32;
    let y1 = sel.top.max(sel.bottom) as f32;
    let rw = (x1 - x0).max(1.0);
    let rh = (y1 - y0).max(1.0);
    let r = Rect::from_xywh(x0, y0, rw, rh)?;

    pm.fill_rect(
        r,
        &paint_of([ACCENT_RGB[0], ACCENT_RGB[1], ACCENT_RGB[2], 36]),
        Transform::identity(),
        None,
    );

    let mut pb = PathBuilder::new();
    pb.push_rect(r);
    if let Some(path) = pb.finish() {
        let stroke = Stroke {
            width: 2.0,
            dash: StrokeDash::new(vec![6.0, 4.0], 0.0),
            ..Default::default()
        };
        pm.stroke_path(
            &path,
            &paint_of([ACCENT_RGB[0], ACCENT_RGB[1], ACCENT_RGB[2], 245]),
            &stroke,
            Transform::identity(),
            None,
        );
    }

    let tick = 7.0f32.min(rw * 0.35).min(rh * 0.35);
    if tick >= 2.0 {
        let mut cb = PathBuilder::new();
        cb.move_to(x0, y0 + tick);
        cb.line_to(x0, y0);
        cb.line_to(x0 + tick, y0);
        cb.move_to(x1 - tick, y0);
        cb.line_to(x1, y0);
        cb.line_to(x1, y0 + tick);
        cb.move_to(x0, y1 - tick);
        cb.line_to(x0, y1);
        cb.line_to(x0 + tick, y1);
        cb.move_to(x1 - tick, y1);
        cb.line_to(x1, y1);
        cb.line_to(x1, y1 - tick);
        if let Some(cpath) = cb.finish() {
            let cstroke = Stroke {
                width: 2.5,
                ..Default::default()
            };
            pm.stroke_path(
                &cpath,
                &paint_of([ACCENT_RGB[0], ACCENT_RGB[1], ACCENT_RGB[2], 255]),
                &cstroke,
                Transform::identity(),
                None,
            );
        }
    }
    Some(pm)
}

/// 渲染源窗口最小化期间的实时贴图帧（保留最后有效画面 + 轻柔压暗 + Claude Editorial 半透明暂停胶囊）。
/// 纯像素渲染（不依赖 Win32 句柄），便于单测与 Light / Dark 视觉自检。
pub(super) fn render_minimized_live_frame(
    last_frame: Option<&Pixmap>,
    w: u32,
    h: u32,
    dpi: u32,
    palette: &Palette,
) -> Option<Pixmap> {
    let (w, h) = (w.max(1), h.max(1));
    let mut pm = match last_frame {
        Some(src) => scale::resample(src, w, h)?,
        None => {
            let mut blank = Pixmap::new(w, h)?;
            blank.fill(tiny_skia::Color::from_rgba8(
                palette.surface[0],
                palette.surface[1],
                palette.surface[2],
                255,
            ));
            blank
        }
    };

    // 1) 轻柔压暗蒙层，保留底层最后一帧内容可读性，同时明确传达已暂停状态
    if let Some(full_r) = Rect::from_xywh(0.0, 0.0, w as f32, h as f32) {
        pm.fill_rect(full_r, &paint_of([20, 20, 19, 68]), Transform::identity(), None);
    }

    // 2) 1px 暖陶土外边框（与实时贴图常规态一致）
    let border_px = [palette.accent[0], palette.accent[1], palette.accent[2], 255];
    let wu = w as usize;
    let hu = h as usize;
    let data = pm.data_mut();
    for x in 0..wu {
        let top = x * 4;
        data[top..top + 4].copy_from_slice(&border_px);
        let bot = ((hu - 1) * wu + x) * 4;
        data[bot..bot + 4].copy_from_slice(&border_px);
    }
    for y in 0..hu {
        let left = (y * wu) * 4;
        data[left..left + 4].copy_from_slice(&border_px);
        let right = (y * wu + (wu - 1)) * 4;
        data[right..right + 4].copy_from_slice(&border_px);
    }

    // 3) 居中 Claude Editorial 半透明暂停胶囊（小窗口自动降级紧凑文案，零裁剪零溢出）
    let ui = Ui::from_dpi(if dpi == 0 { 96 } else { dpi });
    let spec = FontSpec::ui(ui.f(12.5));
    let max_pill_w = (w as i32 - ui.px(16.0)).max(44);
    let pad_x = ui.px(12.0);
    let icon_w = ui.px(8.0);
    let icon_gap = ui.px(8.0);
    let full_text_w = dwrite::measure(MINIMIZED_PAUSE_LABEL, &spec).0;
    let label = if full_text_w.ceil() as i32 + pad_x * 2 + icon_w + icon_gap <= max_pill_w {
        MINIMIZED_PAUSE_LABEL
    } else {
        MINIMIZED_PAUSE_LABEL_COMPACT
    };
    let (tw, th) = dwrite::measure(label, &spec);
    let pill_h = ui.px(32.0).min((h as i32 - 8).max(20));
    let pill_w = (tw.ceil() as i32 + pad_x * 2 + icon_w + icon_gap).min(max_pill_w);
    let px = ((w as i32 - pill_w) / 2).max(4);
    let py = ((h as i32 - pill_h) / 2).max(4);
    let radius = pill_h as f32 * 0.5;

    // 柔和外阴影
    let shadow = SelRect {
        x: px,
        y: py + ui.px(2.0),
        w: pill_w,
        h: pill_h,
    };
    rounded_rect(&mut pm, shadow, radius, [0, 0, 0, 44], None);

    // 半透明胶囊主体 + 暖琥珀描边
    let pill = SelRect {
        x: px,
        y: py,
        w: pill_w,
        h: pill_h,
    };
    rounded_rect(
        &mut pm,
        pill,
        radius,
        [palette.bg[0], palette.bg[1], palette.bg[2], 234],
        Some([
            palette.warning_border[0],
            palette.warning_border[1],
            palette.warning_border[2],
            220,
        ]),
    );

    // 左侧双竖杠暂停符号（暖琥珀语义色）
    let bar_w = ui.f(2.4).max(2.0);
    let bar_h = ui.f(10.0).min(pill_h as f32 * 0.45);
    let bar_gap = ui.f(2.6).max(2.0);
    let ix = px as f32 + pad_x as f32;
    let iy = py as f32 + (pill_h as f32 - bar_h) * 0.5;
    let warn_paint = paint_of(palette.warning);
    if let Some(b1) = Rect::from_xywh(ix, iy, bar_w, bar_h) {
        pm.fill_rect(b1, &warn_paint, Transform::identity(), None);
    }
    if let Some(b2) = Rect::from_xywh(ix + bar_w + bar_gap, iy, bar_w, bar_h) {
        pm.fill_rect(b2, &warn_paint, Transform::identity(), None);
    }

    let tx = ix + icon_w as f32 + icon_gap as f32;
    let ty = py as f32 + (pill_h as f32 - th) * 0.5;
    dwrite::draw(
        &mut pm,
        Point::new(tx, ty),
        label,
        &spec,
        palette.text,
        Transform::identity(),
    );
    Some(pm)
}

/// 使用 `PrintWindow(PW_RENDERFULLCONTENT)` 抓取源窗口当前画面并转为 straight RGBA `Pixmap`。
pub(crate) fn capture_window_frame(source: HWND) -> Option<(Pixmap, (i32, i32))> {
    unsafe {
        if !IsWindow(Some(source)).as_bool() || IsHungAppWindow(source).as_bool() {
            return None;
        }
        let mut r = RECT::default();
        GetWindowRect(source, &mut r).ok()?;
        let w = (r.right - r.left).max(0) as u32;
        let h = (r.bottom - r.top).max(0) as u32;
        if w == 0 || h == 0 || w > 8192 || h > 8192 {
            return None;
        }
        let (dc, bmp, bits) = create_dib(w, h).ok()?;
        let ok = PrintWindow(source, dc, PW_RENDERFULLCONTENT) != 0 || PrintWindow(source, dc, 0) != 0;
        let result = if ok {
            let total = (w as usize) * (h as usize) * 4;
            let src = std::slice::from_raw_parts(bits as *const u8, total);
            let mut rgba = Vec::with_capacity(total);
            for px in src.as_chunks::<4>().0 {
                rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
            }
            IntSize::from_wh(w, h)
                .and_then(|sz| Pixmap::from_vec(rgba, sz))
                .map(|pixmap| (pixmap, (r.left, r.top)))
        } else {
            None
        };
        let _ = DeleteDC(dc);
        let _ = DeleteObject(bmp.into());
        result
    }
}

unsafe fn live_from(hwnd: HWND) -> Option<&'static mut LivePin> {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if ptr == 0 {
            None
        } else {
            Some(&mut *(ptr as *mut LivePin))
        }
    }
}

unsafe extern "system" fn live_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let live = match unsafe { live_from(hwnd) } {
        Some(l) => l,
        None => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    };

    match msg {
        WM_PAINT => unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut r = RECT::default();
            let _ = GetClientRect(hwnd, &mut r);
            if live.source_minimized {
                let cw = (r.right - r.left).max(1) as u32;
                let ch = (r.bottom - r.top).max(1) as u32;
                let dpi = GetDpiForWindow(hwnd);
                if let Some(pm) =
                    render_minimized_live_frame(live.last_frame.as_ref(), cw, ch, dpi, super::theme_palette())
                {
                    let bgra = scale::to_bgra_premul(&pm, 255);
                    let bmi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: cw as i32,
                            biHeight: -(ch as i32),
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: BI_RGB.0,
                            ..Default::default()
                        },
                        bmiColors: [Default::default()],
                    };
                    SetDIBitsToDevice(
                        hdc,
                        0,
                        0,
                        cw,
                        ch,
                        0,
                        0,
                        0,
                        ch,
                        bgra.as_ptr() as *const core::ffi::c_void,
                        &bmi,
                        DIB_RGB_COLORS,
                    );
                }
            } else {
                let brush = CreateSolidBrush(COLORREF(crate::theme::ACCENT_COLORREF));
                let _ = FrameRect(hdc, &r, brush);
                let _ = DeleteObject(brush.into());
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        },
        WM_SIZE => {
            live.update_thumbnail();
            if live.source_minimized {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_LIVE_SNAPSHOT_READY => {
            live.on_snapshot_ready();
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_LIVE_HEALTH => {
            if !live.on_health_tick() {
                let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if !live.source_alive() {
                let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                return LRESULT(0);
            }
            let mut pt = POINT::default();
            let mut r = RECT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
                let _ = GetWindowRect(hwnd, &mut r);
                let _ = SetCapture(hwnd);
            }
            live.dragging = true;
            live.drag_cursor = (pt.x, pt.y);
            live.win_origin = (r.left, r.top);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if live.dragging && (wparam.0 as u32 & 0x1) != 0 {
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                    let nx = live.win_origin.0 + (pt.x - live.drag_cursor.0);
                    let ny = live.win_origin.1 + (pt.y - live.drag_cursor.1);
                    let _ = SetWindowPos(
                        hwnd,
                        Some(live.topmost_hwnd()),
                        nx,
                        ny,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            } else if let Some(start) = live.rbtn_down {
                if (wparam.0 as u32 & 0x2) != 0 {
                    let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                    live.roi_drag_cur = (x, y);
                    if !live.roi_dragging && exceeds_roi_drag_threshold(start, (x, y)) {
                        live.roi_dragging = true;
                    }
                    if live.roi_dragging {
                        live.update_roi_overlay();
                    }
                } else {
                    live.cancel_roi_drag();
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if live.dragging {
                live.dragging = false;
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if HWND(lparam.0 as *mut _) != hwnd {
                live.dragging = false;
                live.cancel_roi_drag();
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if !live.source_alive() {
                let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                return LRESULT(0);
            }
            let delta = (wparam.0 >> 16) as u16 as i16;
            let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
            if ctrl {
                live.apply_alpha(if delta > 0 { LIVE_ALPHA_STEP } else { -LIVE_ALPHA_STEP });
            } else {
                live.rescale(1.0 + delta as f32 / 1200.0);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u32;
            let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
            let not_repeat = (lparam.0 as u32 >> 30) & 1 == 0;
            match vk {
                0x1B => {
                    if live.roi_dragging || live.rbtn_down.is_some() {
                        live.cancel_roi_drag();
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                    } else {
                        let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                    }
                }
                0x57 if ctrl && not_repeat => {
                    let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                }
                0x54 if !ctrl && not_repeat => live.toggle_topmost(),
                _ => {}
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            if !live.source_alive() {
                let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                return LRESULT(0);
            }
            if !live.dragging && !live.source_minimized {
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                live.rbtn_down = Some((x, y));
                live.roi_drag_cur = (x, y);
                live.roi_dragging = false;
                unsafe {
                    let _ = SetCapture(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            let start = live.rbtn_down.take();
            let was_roi_drag = live.roi_dragging;
            live.roi_dragging = false;
            live.destroy_roi_overlay();
            if start.is_some() {
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            if !live.source_alive() {
                let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                return LRESULT(0);
            }
            if was_roi_drag {
                if let Some(sp) = start {
                    let mut cr = RECT::default();
                    unsafe {
                        let _ = GetClientRect(hwnd, &mut cr);
                    }
                    let cw = cr.right - cr.left;
                    let ch = cr.bottom - cr.top;
                    live.sync_source_size();
                    let cur_src = live.current_source_rect();
                    if let Some(new_roi) =
                        client_rect_to_source_roi(sp, (x, y), cw, ch, cur_src, live.src_w, live.src_h)
                    {
                        let sel_client = normalize_client_drag_rect(sp, (x, y), cw, ch);
                        live.apply_roi(new_roi, sel_client);
                    }
                }
                return LRESULT(0);
            }
            use crate::app::popmenu::MenuIcon;
            let mut items = vec![Item::new(IDM_LIVE_FREEZE, "转为图像贴图").with_icon(MenuIcon::Pin)];
            if live.source_roi.is_some() {
                items.push(Item::new(IDM_LIVE_RESET_ROI, "恢复完整窗口").with_icon(MenuIcon::Restore));
            }
            items.push(
                Item::new(IDM_LIVE_TOPMOST, "置顶")
                    .with_icon(MenuIcon::Topmost)
                    .with_shortcut("T")
                    .with_checked(live.topmost)
                    .with_sep(),
            );
            items.push(
                Item::new(IDM_LIVE_CLOSE, "关闭")
                    .with_icon(MenuIcon::Close)
                    .with_shortcut("Esc")
                    .with_sep(),
            );
            let palette = super::theme_palette();
            // 结束 `&mut LivePin` 借用后再进入右键菜单嵌套消息循环，返回后重新取回存活指针
            if let Some(sel) = popmenu::popup_at(hwnd, items, palette, Anchor::BelowRight)
                && let Some(live) = unsafe { live_from(hwnd) }
            {
                match sel {
                    IDM_LIVE_FREEZE => {
                        let frozen = if live.source_minimized {
                            live.last_frame.as_ref().and_then(scale::unpremultiply_pixmap)
                        } else {
                            live.capture_cropped_frame()
                        };
                        if let Some(pm) = frozen {
                            let mut r = RECT::default();
                            unsafe {
                                let _ = GetWindowRect(hwnd, &mut r);
                            }
                            let hinst = live.hinstance;
                            if super::create(pm, hinst, PinPosition::Original, Some((r.left, r.top)), true).is_ok() {
                                let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                            }
                        }
                    }
                    IDM_LIVE_RESET_ROI => live.reset_roi(),
                    IDM_LIVE_TOPMOST => live.toggle_topmost(),
                    IDM_LIVE_CLOSE => {
                        let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_NCDESTROY => unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_LIVE_HEALTH);
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            if ptr != 0 {
                let mut live = Box::from_raw(ptr as *mut LivePin);
                // 先置 alive=false 再清队列，确保在途后台 PrintWindow 绝不会在销毁后写入僵尸快照。
                live.alive.store(false, Ordering::Release);
                if let Ok(mut q) = LIVE_SNAPSHOTS.lock() {
                    q.retain(|item| item.hwnd_raw != hwnd.0 as usize);
                }
                live.destroy_roi_overlay();
                if live.thumb != 0 {
                    let _ = DwmUnregisterThumbnail(live.thumb);
                }
                drop(live);
            } else if let Ok(mut q) = LIVE_SNAPSHOTS.lock() {
                q.retain(|item| item.hwnd_raw != hwnd.0 as usize);
            }
            live_pins().retain(|&h| h != hwnd.0 as usize);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        },
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excluded_window_classes_block_shell_desktop_and_loupe() {
        assert!(is_excluded_window_class("Progman"));
        assert!(is_excluded_window_class("WorkerW"));
        assert!(is_excluded_window_class("Shell_TrayWnd"));
        assert!(is_excluded_window_class("Shell_SecondaryTrayWnd"));
        assert!(is_excluded_window_class("loupe.pin"));
        assert!(is_excluded_window_class("loupe.pin.live"));
        assert!(is_excluded_window_class("loupe.pin.live.roi"));
        assert!(!is_excluded_window_class("Chrome_WidgetWin_1"));
        assert!(!is_excluded_window_class("Notepad"));
    }

    #[test]
    fn initial_and_scaled_live_size_preserve_aspect_and_bounds() {
        let (w, h, s) = compute_initial_live_size(1920, 1080, 960, 640);
        assert_eq!((w, h), (960, 540));
        assert!((s - 0.5).abs() < 1e-4);

        // 小窗口不放大
        let (sw, sh, ss) = compute_initial_live_size(400, 300, 960, 640);
        assert_eq!((sw, sh), (400, 300));
        assert!((ss - 1.0).abs() < 1e-4);

        // 极限缩小与放大受安全边界钳位
        let (min_w, min_h, _) = compute_live_scaled_size(1000, 500, 0.01);
        assert!(min_w >= LIVE_MIN_SIDE && min_h >= LIVE_MIN_SIDE);
        let (max_w, max_h, _) = compute_live_scaled_size(1000, 500, 20.0);
        assert!(max_w <= LIVE_MAX_SIDE && max_h <= LIVE_MAX_SIDE);
    }

    #[test]
    fn live_alpha_steps_and_clamps() {
        assert_eq!(step_live_alpha(255, 25), 255);
        assert_eq!(step_live_alpha(255, -25), 230);
        assert_eq!(step_live_alpha(30, -25), LIVE_ALPHA_MIN);
    }

    #[test]
    fn live_pause_state_machine_transitions_minimized_and_restored() {
        assert_eq!(step_live_pause(false, false), LivePauseTransition::SteadyActive);
        assert_eq!(step_live_pause(false, true), LivePauseTransition::EnteredMinimized);
        assert_eq!(step_live_pause(true, true), LivePauseTransition::SteadyMinimized);
        assert_eq!(step_live_pause(true, false), LivePauseTransition::RestoredFromMinimized);
    }

    #[test]
    fn client_rect_to_source_roi_maps_full_and_nested_subcrop() {
        let full = full_source_rect(1000, 800);
        // 客户区 502x402（扣除 1px 外框后内容区 500x400），拖选 [101..301, 101..301] 映射为 [200..600, 200..600]
        let roi =
            client_rect_to_source_roi((101, 101), (301, 301), 502, 402, full, 1000, 800).expect("有效框选应生成源 ROI");
        assert_eq!((roi.left, roi.top, roi.right, roi.bottom), (200, 200, 600, 600));

        // 反向拖拽（右下向左上）映射结果完全一致
        let rev =
            client_rect_to_source_roi((301, 301), (101, 101), 502, 402, full, 1000, 800).expect("反向拖拽应正常归一化");
        assert_eq!((rev.left, rev.top, rev.right, rev.bottom), (200, 200, 600, 600));

        // 嵌套二次裁切：在已裁切的 [200..600, 200..600] 基础上继续取中心四分之一
        let nested = client_rect_to_source_roi((51, 51), (151, 151), 202, 202, roi, 1000, 800)
            .expect("嵌套二次框选应映射到子区域");
        assert_eq!(
            (nested.left, nested.top, nested.right, nested.bottom),
            (300, 300, 500, 500)
        );
    }

    #[test]
    fn roi_clamps_to_source_bounds_and_rejects_tiny_drags() {
        // 拖拽门槛（6px）
        assert!(!exceeds_roi_drag_threshold((100, 100), (106, 106)));
        assert!(exceeds_roi_drag_threshold((100, 100), (107, 100)));
        assert!(exceeds_roi_drag_threshold((100, 100), (100, 93)));

        let full = full_source_rect(1000, 800);
        // 客户区选区 < 20x20 应拒绝
        assert!(client_rect_to_source_roi((100, 100), (119, 140), 502, 402, full, 1000, 800).is_none());
        assert!(client_rect_to_source_roi((100, 100), (140, 119), 502, 402, full, 1000, 800).is_none());
        assert!(client_rect_to_source_roi((100, 100), (110, 110), 502, 402, full, 1000, 800).is_none());

        // 拖拽越出客户区边界时安全钳位到源窗口 [0..1000, 0..800]
        let clamped_drag = client_rect_to_source_roi((-40, -30), (251, 201), 502, 402, full, 1000, 800)
            .expect("越界拖拽应钳位至内容区");
        assert_eq!(
            (
                clamped_drag.left,
                clamped_drag.top,
                clamped_drag.right,
                clamped_drag.bottom
            ),
            (0, 0, 500, 400)
        );

        // 直接钳位源坐标：越界部分收缩到 [0..src_w, 0..src_h]
        let clamped = clamp_source_roi(
            RECT {
                left: -50,
                top: 100,
                right: 1200,
                bottom: 900,
            },
            1000,
            800,
        )
        .expect("越界 ROI 应安全钳位");
        assert_eq!(
            (clamped.left, clamped.top, clamped.right, clamped.bottom),
            (0, 100, 1000, 800)
        );

        // 钳位后宽度或高度 < 16px 应拒绝
        assert!(
            clamp_source_roi(
                RECT {
                    left: 10,
                    top: 10,
                    right: 25,
                    bottom: 100,
                },
                1000,
                800,
            )
            .is_none()
        );
        assert!(
            clamp_source_roi(
                RECT {
                    left: 990,
                    top: 10,
                    right: 1100,
                    bottom: 100,
                },
                1000,
                800,
            )
            .is_none()
        );
        // 源窗口本身小于 16px 时不接受 ROI
        assert!(
            clamp_source_roi(
                RECT {
                    left: 0,
                    top: 0,
                    right: 12,
                    bottom: 12,
                },
                12,
                12,
            )
            .is_none()
        );
    }

    #[test]
    fn build_thumbnail_props_handles_roi_clamping_and_full_window_reset() {
        let client = RECT {
            left: 0,
            top: 0,
            right: 400,
            bottom: 300,
        };
        // 初始无 ROI：不附带 DWM_TNP_RECTSOURCE
        let p_initial = build_thumbnail_props(client, 1000, 800, None, false, false);
        let init_flags = p_initial.dwFlags;
        let init_vis = p_initial.fVisible;
        assert_eq!(init_flags & DWM_TNP_RECTSOURCE, 0);
        assert_eq!(init_vis, BOOL(1));

        // 启用 ROI：附带 DWM_TNP_RECTSOURCE 且钳位到源窗口范围
        let p_roi = build_thumbnail_props(
            client,
            1000,
            800,
            Some(RECT {
                left: 100,
                top: 50,
                right: 1200,
                bottom: 500,
            }),
            true,
            false,
        );
        let roi_flags = p_roi.dwFlags;
        let roi_rc = p_roi.rcSource;
        assert_ne!(roi_flags & DWM_TNP_RECTSOURCE, 0);
        assert_eq!(
            (roi_rc.left, roi_rc.top, roi_rc.right, roi_rc.bottom),
            (100, 50, 1000, 500)
        );

        // 恢复完整窗口（source_roi = None, force_full_source_rect = true）：显式写回整窗矩形清除 DWM 缓存
        let p_reset = build_thumbnail_props(client, 1000, 800, None, true, true);
        let reset_flags = p_reset.dwFlags;
        let reset_rc = p_reset.rcSource;
        let reset_vis = p_reset.fVisible;
        assert_ne!(reset_flags & DWM_TNP_RECTSOURCE, 0);
        assert_eq!(
            (reset_rc.left, reset_rc.top, reset_rc.right, reset_rc.bottom),
            (0, 0, 1000, 800)
        );
        assert_eq!(reset_vis, BOOL(0));
    }

    #[test]
    fn crop_rgba_roi_extracts_exact_pixels_and_handles_scaled_captures() {
        // 构造 100x80 测试底图，每像素编码为 [x, y, 200, 255]
        let (w, h) = (100u32, 80u32);
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                data.extend_from_slice(&[x as u8, y as u8, 200, 255]);
            }
        }
        let src = Pixmap::from_vec(data, IntSize::from_wh(w, h).unwrap()).unwrap();

        // 1:1 像素对齐裁切 [20..60, 15..55]
        let roi = RECT {
            left: 20,
            top: 15,
            right: 60,
            bottom: 55,
        };
        let cropped = crop_rgba_roi(&src, roi, 100, 80).expect("1:1 裁切应成功");
        assert_eq!((cropped.width(), cropped.height()), (40, 40));
        assert_eq!(&cropped.data()[0..4], &[20, 15, 200, 255]);
        let last = ((39 * 40 + 39) * 4) as usize;
        assert_eq!(&cropped.data()[last..last + 4], &[59, 54, 200, 255]);

        // 抓帧尺寸与源尺寸按 2x 比例不同时按比例映射（src_w=50, src_h=40, pixmap=100x80）
        let scaled_roi = RECT {
            left: 10,
            top: 10,
            right: 30,
            bottom: 25,
        };
        let scaled_crop = crop_rgba_roi(&src, scaled_roi, 50, 40).expect("比例裁切应成功");
        assert_eq!((scaled_crop.width(), scaled_crop.height()), (40, 30));
        assert_eq!(&scaled_crop.data()[0..4], &[20, 20, 200, 255]);

        // 完全在图外或零面积返回 None
        assert!(
            crop_rgba_roi(
                &src,
                RECT {
                    left: 120,
                    top: 10,
                    right: 160,
                    bottom: 40,
                },
                100,
                80,
            )
            .is_none()
        );
    }

    #[test]
    fn live_roi_overlay_pixmap_draws_terracotta_dashed_frame() {
        let pm = draw_live_roi_overlay_pixmap(
            200,
            150,
            RECT {
                left: 20,
                top: 20,
                right: 140,
                bottom: 110,
            },
        )
        .expect("叠层渲染应成功");
        assert_eq!((pm.width(), pm.height()), (200, 150));
        // 选区外保持完全透明
        let outside = ((5 * 200 + 5) * 4) as usize;
        assert_eq!(pm.data()[outside + 3], 0);
        // 选区内部有轻柔暖陶土填充
        let inside = ((65 * 200 + 80) * 4) as usize;
        assert!(pm.data()[inside + 3] > 0 && pm.data()[inside + 3] < 80);
        // 选区左上角 L 刻度有高不透明度暖陶土着墨
        let corner = ((20 * 200 + 20) * 4) as usize;
        assert!(pm.data()[corner + 3] >= 200);
    }

    #[test]
    fn minimized_live_frame_retains_last_frame_and_renders_pill_in_light_and_dark() {
        use crate::theme::{DARK, LIGHT};

        let mut last = Pixmap::new(320, 200).unwrap();
        last.fill(tiny_skia::Color::from_rgba8(40, 110, 190, 255));

        for palette in [&LIGHT, &DARK] {
            let out = render_minimized_live_frame(Some(&last), 360, 220, 96, palette).unwrap();
            assert_eq!((out.width(), out.height()), (360, 220));
            // 边缘外框为强调色，内部非胶囊区仍保留蓝底特征（非黑屏）
            let corner_inside = ((12 * 360 + 12) * 4) as usize;
            assert!(
                out.data()[corner_inside + 2] > out.data()[corner_inside] + 40,
                "应保留原蓝色底帧而非闪黑"
            );
            // 中心胶囊区覆盖原底帧，呈现主题底色或文字着墨
            let center = ((110 * 360 + 180) * 4) as usize;
            assert_ne!(
                &out.data()[center..center + 4],
                &out.data()[corner_inside..corner_inside + 4]
            );

            // 无保留帧且极小尺寸下也不崩溃
            let tiny = render_minimized_live_frame(None, 80, 64, 96, palette).unwrap();
            assert_eq!((tiny.width(), tiny.height()), (80, 64));
        }
    }
}
