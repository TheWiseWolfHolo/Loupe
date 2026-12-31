// SPDX-License-Identifier: GPL-3.0-only
//! 超长贴图首帧工作区适配、定高垂直滚动视口、按需视口切片重采样与外置独立悬浮滚动条：
//! - 首帧高度超过目标显示器工作区 88% 时保持可读宽度（除非宽度同样超限），将视口夹紧在工作区内；
//! - 滚动模式下仅切出 `[scroll_y .. scroll_y + viewport_h]` 可见切片上屏，高倍缩放走按需局部切片重采样，
//!   导出/编辑/保存始终走 100% 完整底图；
//! - 在截图右边界外侧拼接完全透明（默认 alpha=0）的外置独立滑槽，仅在滚轮/键盘滚动、拖拽滑块或光标靠近右侧触发区时
//!   平滑浮现 3px 细胶囊，悬停或拖拽时舒展为 5px 暖陶土胶囊并配轻柔半透明轨道，零像素遮挡截图内容。

use std::cell::Cell;
use std::time::{Duration, Instant};

use tiny_skia::{FillRule, IntSize, Pixmap, Stroke, Transform};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowRect, KillTimer, SPI_GETCLIENTAREAANIMATION, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetTimer,
    SetWindowPos, SystemParametersInfoW,
};

use crate::overlay::geometry::SelRect;
use crate::overlay::shape::{paint_of, rounded_path};
use crate::theme::Palette;

use super::border;
use super::roi::{EDGE_HIT_PX, ResizeEdge};
use super::window::PinWindow;
use super::zoom::clamped_size_for_pin;

/// 滚动条渐隐动画与空闲隐藏定时器 ID（静止后立即销毁，0% CPU）。
pub(super) const TIMER_SCROLL_FADE: usize = 1005;
/// 超长贴图首帧允许占据显示器工作区高度的最大比例（88%）。
pub(super) const WORK_AREA_MAX_HEIGHT_RATIO: f32 = 0.88;
/// 单格普通滚轮垂直滚动步长（物理像素）。
pub(super) const WHEEL_SCROLL_STEP_PX: i32 = 80;
/// 滚动视口最小高度（物理像素）。
const MIN_VIEWPORT_H: u32 = 160;
/// 渐隐动画帧间隔（约 60fps，仅在透明度变化期间运行）。
const FADE_TICK_MS: u32 = 16;
/// 光标离开右侧触发区或滚轮/键盘停止后的空闲淡出延时（毫秒）。
pub(super) const IDLE_HIDE_MS: u64 = 650;
const FADE_IN_STEP: f32 = 0.16;
const FADE_OUT_STEP: f32 = 0.08;
/// 启用按需视口切片重采样的虚拟高度阈值（超过此值绝不分配整张超大画布）。
pub(super) const SLICE_RESAMPLE_HEIGHT_THRESHOLD: u32 = 4096;
/// 启用按需视口切片重采样的虚拟总像素阈值（800 万像素）。
pub(super) const SLICE_RESAMPLE_PIXEL_THRESHOLD: u64 = 8_000_000;

/// 首帧工作区适配计算结果（纯数据，便于单测）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct InitialViewportFit {
    /// 目标缩放后完整画布宽（含边框留白）。
    pub(super) scaled_w: u32,
    /// 目标缩放后完整画布高（含边框留白）。
    pub(super) scaled_h: u32,
    /// 窗口实际显示视口高度（`<= scaled_h`）。
    pub(super) viewport_h: u32,
    /// 启用滚动模式时记住的视口高度上限；普通贴图为 `None`。
    pub(super) height_cap: Option<u32>,
    /// 最大允许垂直滚动偏移量（`scaled_h - viewport_h`）。
    pub(super) max_scroll_y: i32,
}

impl InitialViewportFit {
    pub(super) fn is_scrollable(self) -> bool {
        self.max_scroll_y > 0
    }
}

/// 外置独立滚动条几何信息（客户区坐标，位于 `[content_w .. content_w + rail_gutter]` 外槽内）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ScrollbarGeometry {
    pub(super) track_x: i32,
    pub(super) track_top: i32,
    pub(super) track_h: i32,
    pub(super) bar_w: i32,
    pub(super) thumb_y: i32,
    pub(super) thumb_h: i32,
    pub(super) hit_left: i32,
    pub(super) hit_right: i32,
}

impl ScrollbarGeometry {
    pub(super) fn travel(self) -> i32 {
        (self.track_h - self.thumb_h).max(0)
    }

    pub(super) fn hit_strip(self, x: i32, y: i32) -> bool {
        x >= self.hit_left && x < self.hit_right && y >= self.track_top && y < self.track_top + self.track_h
    }

    pub(super) fn hit_thumb(self, x: i32, y: i32) -> bool {
        x >= self.hit_left && x < self.hit_right && y >= self.thumb_y && y < self.thumb_y + self.thumb_h
    }
}

/// 滚动模式下边缘拖拽状态（滚动中上下边调整视口高度，左右/四角等比缩放宽度）。
#[derive(Clone, Copy, Debug)]
pub(super) struct ScrollableResizeDrag {
    pub(super) edge: ResizeEdge,
    pub(super) start_cursor: (i32, i32),
    pub(super) start_rect: RECT,
    pub(super) start_content_w: u32,
    pub(super) start_view_h: u32,
    pub(super) start_was_scrollable: bool,
}

/// 贴图垂直滚动视口、虚拟高倍缩放尺寸与外置独立滚动条状态。
#[derive(Clone, Debug, Default)]
pub(super) struct PinScroll {
    pub(super) scroll_y: i32,
    pub(super) max_scroll_y: i32,
    pub(super) viewport_h: u32,
    pub(super) height_cap: Option<u32>,
    /// 当前逻辑缩放后的完整画布尺寸（深放大按需切片模式下大于 `scaled` 缓冲高度）。
    pub(super) virtual_w: u32,
    pub(super) virtual_h: u32,
    /// `true` 时表示 `self.scaled` 仅缓存当前可见视口切片，绝不分配完整超高画布。
    pub(super) sliced_mode: bool,
    /// 切片模式当前是否处于最近邻预览态（停手 120ms 后由 `finalize_preview` 精修）。
    pub(super) sliced_rough: bool,
    /// 已缓存切片的精确键值 `(virtual_w, virtual_h, scroll_y, viewport_h, rough)`。
    pub(super) sliced_cache_key: Option<(u32, u32, i32, u32, bool)>,
    /// 记录切片缓存指针与尺寸，用于自动识别外部模块覆写 `self.scaled` / `self.original`。
    pub(super) sliced_cache_ptr: Cell<usize>,
    pub(super) sliced_cache_dims: Cell<(u32, u32)>,
    pub(super) sliced_orig_ptr: Cell<usize>,
    last_content_h: u32,
    pub(super) bar_alpha: f32,
    bar_target: f32,
    tracking_leave: bool,
    in_right_zone: bool,
    last_activity: Option<Instant>,
    pub(super) thumb_drag: Option<(i32, i32)>,
    pub(super) bar_hovered: bool,
    pub(super) resizing: Option<ScrollableResizeDrag>,
}

impl PinScroll {
    pub(super) fn from_fit(fit: InitialViewportFit) -> Self {
        Self {
            scroll_y: 0,
            max_scroll_y: fit.max_scroll_y,
            viewport_h: fit.viewport_h,
            height_cap: fit.height_cap,
            virtual_w: fit.scaled_w.max(1),
            virtual_h: fit.scaled_h.max(1),
            sliced_mode: false,
            sliced_rough: false,
            sliced_cache_key: None,
            sliced_cache_ptr: Cell::new(0),
            sliced_cache_dims: Cell::new((0, 0)),
            sliced_orig_ptr: Cell::new(0),
            last_content_h: fit.scaled_h,
            bar_alpha: 0.0,
            bar_target: 0.0,
            tracking_leave: false,
            in_right_zone: false,
            last_activity: None,
            thumb_drag: None,
            bar_hovered: false,
            resizing: None,
        }
    }

    /// 判断当前是否仍处于有效的按需切片缓存模式（未被外部模块直接替换 `scaled` 或 `original`）。
    pub(super) fn is_sliced_active(&self, scaled: &Pixmap, original: &Pixmap) -> bool {
        self.sliced_mode
            && scaled.data().as_ptr() as usize == self.sliced_cache_ptr.get()
            && (scaled.width(), scaled.height()) == self.sliced_cache_dims.get()
            && original.data().as_ptr() as usize == self.sliced_orig_ptr.get()
    }

    pub(super) fn mark_sliced_cache(&self, slice: &Pixmap, original: &Pixmap) {
        self.sliced_cache_ptr.set(slice.data().as_ptr() as usize);
        self.sliced_cache_dims.set((slice.width(), slice.height()));
        self.sliced_orig_ptr.set(original.data().as_ptr() as usize);
    }

    pub(super) fn clear_sliced_mode(&mut self, w: u32, h: u32) {
        self.virtual_w = w.max(1);
        self.virtual_h = h.max(1);
        self.sliced_mode = false;
        self.sliced_rough = false;
        self.sliced_cache_key = None;
        self.sliced_cache_ptr.set(0);
        self.sliced_cache_dims.set((0, 0));
        self.sliced_orig_ptr.set(0);
    }

    /// 当内容总高度变化（缩放、编辑写回、切边框、旋转等）时同步视口高度与滚动范围，
    /// 并尽量按比例保留当前阅读位置。
    pub(super) fn sync_content_height(&mut self, content_h: u32) -> u32 {
        let ch = content_h.max(1);
        let prev_max = self.max_scroll_y;
        let prev_h = self.last_content_h;
        if let Some(cap) = self.height_cap {
            let vh = ch.min(cap.max(1));
            let next_max = ch.saturating_sub(vh) as i32;
            if prev_h > 0 && prev_h != ch && prev_max > 0 && next_max > 0 {
                let frac = self.scroll_y as f64 / prev_max as f64;
                self.scroll_y = (frac * next_max as f64).round() as i32;
            }
            self.viewport_h = vh;
            self.max_scroll_y = next_max;
            self.scroll_y = self.scroll_y.clamp(0, next_max);
        } else {
            self.viewport_h = ch;
            self.max_scroll_y = 0;
            self.scroll_y = 0;
        }
        self.last_content_h = ch;
        if self.max_scroll_y == 0 {
            self.bar_alpha = 0.0;
            self.bar_target = 0.0;
            self.bar_hovered = false;
            self.in_right_zone = false;
            self.thumb_drag = None;
        }
        self.viewport_h
    }

    pub(super) fn set_viewport_cap(&mut self, next_cap: u32, content_h: u32) -> u32 {
        let ch = content_h.max(1);
        let clamped = next_cap.clamp(MIN_VIEWPORT_H.min(ch), ch);
        self.height_cap = Some(clamped);
        self.sync_content_height(ch)
    }
}

/// 纯函数：判断当前缩放目标是否应走按需视口切片重采样，避免深放大超长贴图分配巨型整图画布。
pub(super) fn should_use_viewport_slicing(is_tall_pin: bool, virt_w: u32, virt_h: u32) -> bool {
    is_tall_pin
        && (virt_h > SLICE_RESAMPLE_HEIGHT_THRESHOLD
            || (virt_w as u64).saturating_mul(virt_h as u64) > SLICE_RESAMPLE_PIXEL_THRESHOLD)
}

/// 纯函数：计算滚动状态下附加在截图右边界外侧的透明独立滚动条槽宽（物理像素）。
pub(super) fn rail_gutter_px(dpi_scale: f32) -> u32 {
    let k = dpi_scale.max(1.0);
    (12.0 * k).round().clamp(10.0, 22.0) as u32
}

/// 纯函数：判断客户区光标 `(x, y)` 是否落入右侧唤出接近区（`content_w - 24*k .. content_w`）
/// 或外置透明滚槽（`content_w .. window_w`）；主图主体区域返回 `false`（不主动显示滚动条）。
pub(super) fn in_right_approach_zone(
    x: i32,
    y: i32,
    content_w: u32,
    window_w: u32,
    view_h: u32,
    dpi_scale: f32,
) -> bool {
    let cw = content_w as i32;
    let ww = window_w.max(content_w) as i32;
    let vh = view_h as i32;
    if cw <= 0 || vh <= 0 || y < 0 || y >= vh || x < 0 || x >= ww {
        return false;
    }
    let approach = (24.0 * dpi_scale.max(1.0)).round() as i32;
    x >= (cw - approach).max(0)
}

/// 纯函数：根据贴图原始含边框尺寸与目标显示器 `rcWork` 宽高，计算首帧适配与滚动视口参数。
/// - 普通贴图（`orig_h <= 88% * work_h`）：不缩放、不截断、不启用滚动；
/// - 超高贴图（`orig_h > 88% * work_h`）：保持 100% 宽度（仅当宽也超工作区时按宽等比缩小），
///   视口高度夹紧到 `<= 88% * work_h`，并开启垂直滚动视口。
pub(super) fn compute_initial_viewport_fit(orig_w: u32, orig_h: u32, work_w: i32, work_h: i32) -> InitialViewportFit {
    let ow = orig_w.max(1);
    let oh = orig_h.max(1);
    let ww = work_w.max(64) as u32;
    let wh = work_h.max(64) as u32;
    let max_view_h = ((wh as f32 * WORK_AREA_MAX_HEIGHT_RATIO).floor() as u32)
        .max(MIN_VIEWPORT_H.min(wh))
        .min(wh);

    if oh <= max_view_h {
        let (scaled_w, scaled_h) = if ow > ww {
            let s = ww as f32 / ow as f32;
            (ww.max(1), ((oh as f32 * s).round() as u32).max(1))
        } else {
            (ow, oh)
        };
        return InitialViewportFit {
            scaled_w,
            scaled_h,
            viewport_h: scaled_h,
            height_cap: None,
            max_scroll_y: 0,
        };
    }

    let (scaled_w, scaled_h) = if ow > ww {
        let s = ww as f32 / ow as f32;
        (ww.max(1), ((oh as f32 * s).round() as u32).max(1))
    } else {
        (ow, oh)
    };

    if scaled_h > max_view_h {
        InitialViewportFit {
            scaled_w,
            scaled_h,
            viewport_h: max_view_h,
            height_cap: Some(max_view_h),
            max_scroll_y: (scaled_h - max_view_h) as i32,
        }
    } else {
        InitialViewportFit {
            scaled_w,
            scaled_h,
            viewport_h: scaled_h,
            height_cap: None,
            max_scroll_y: 0,
        }
    }
}

/// 纯函数：普通鼠标滚轮增量映射到新 `scroll_y`（向上滚减少偏移、向下滚增加偏移，严格钳位）。
pub(super) fn apply_wheel_delta(scroll_y: i32, max_scroll_y: i32, wheel_delta: i16) -> i32 {
    let max_s = max_scroll_y.max(0);
    if max_s == 0 || wheel_delta == 0 {
        return scroll_y.clamp(0, max_s);
    }
    let mut step = (-f32::from(wheel_delta) / 120.0 * WHEEL_SCROLL_STEP_PX as f32).round() as i32;
    if step == 0 {
        step = -i32::from(wheel_delta.signum());
    }
    scroll_y.saturating_add(step).clamp(0, max_s)
}

/// 纯函数：将滑块拖拽位移 `dy` 转换为新 `scroll_y`（严格钳位至 `0..=max_scroll_y`）。
pub(super) fn drag_delta_to_scroll_y(start_scroll_y: i32, dy: i32, max_scroll_y: i32, travel: i32) -> i32 {
    let max_s = max_scroll_y.max(0);
    if max_s == 0 || travel <= 0 {
        return 0;
    }
    let delta = (dy as f64 * max_s as f64 / travel as f64).round() as i32;
    start_scroll_y.saturating_add(delta).clamp(0, max_s)
}

/// 纯函数：点击轨道某 Y 位置时将滑块中心定位到该处。
pub(super) fn track_click_to_scroll_y(click_y: i32, geom: ScrollbarGeometry, max_scroll_y: i32) -> i32 {
    let max_s = max_scroll_y.max(0);
    let travel = geom.travel();
    if max_s == 0 || travel <= 0 {
        return 0;
    }
    let desired_top = (click_y - geom.thumb_h / 2 - geom.track_top).clamp(0, travel);
    ((desired_top as f64 / travel as f64) * max_s as f64)
        .round()
        .clamp(0.0, max_s as f64) as i32
}

/// 纯函数：推进滚动条渐隐透明度（关闭系统动画时立即到位）。
pub(super) fn step_fade_alpha(alpha: f32, target: f32, animations_enabled: bool) -> f32 {
    let target = target.clamp(0.0, 1.0);
    if !animations_enabled {
        return target;
    }
    if target > alpha {
        (alpha + FADE_IN_STEP).min(target)
    } else {
        (alpha - FADE_OUT_STEP).max(target)
    }
}

/// 纯函数：计算位于截图右边界外侧透明槽 `[content_w .. content_w + rail_gutter]` 内的悬浮胶囊滚动条几何。
/// - 滑块与截图右边界之间保留 `3px * dpi` 空气间隙（`track_x >= content_w + 2`），零像素重叠；
/// - 常规/滚轮态为 3px 极细胶囊，直接悬停或拖拽（`active == true`）时围绕同一中心线舒展为 5px。
pub(super) fn compute_scrollbar_geometry(
    content_w: u32,
    view_h: u32,
    content_h: u32,
    scroll_y: i32,
    max_scroll_y: i32,
    dpi_scale: f32,
    active: bool,
) -> Option<ScrollbarGeometry> {
    if max_scroll_y <= 0 || content_h <= view_h || content_w < 24 || view_h < 40 {
        return None;
    }
    let k = dpi_scale.max(1.0);
    let gutter = rail_gutter_px(k) as i32;
    let gap = (3.0 * k).round().clamp(2.0, 6.0) as i32;
    let idle_bar_w = (3.0 * k).round().clamp(3.0, 6.0) as i32;
    let active_bar_w = (5.0 * k).round().clamp(5.0, 10.0) as i32;
    let bar_w = if active { active_bar_w } else { idle_bar_w };
    let active_track_x = content_w as i32 + gap;
    let track_x = if active {
        active_track_x
    } else {
        active_track_x + (active_bar_w - idle_bar_w) / 2
    };
    let v_margin = (8.0 * k).round() as i32;
    let track_top = v_margin.min(view_h as i32 / 3);
    let track_bottom = (view_h as i32 - v_margin).max(track_top + 16);
    let track_h = (track_bottom - track_top).max(1);
    let min_thumb = ((28.0 * k).round() as i32).min(track_h);
    let ratio = (view_h as f32 / content_h.max(1) as f32).clamp(0.0, 1.0);
    let thumb_h = ((track_h as f32 * ratio).round() as i32).clamp(min_thumb, track_h);
    let travel = (track_h - thumb_h).max(0);
    let frac = scroll_y.clamp(0, max_scroll_y) as f32 / max_scroll_y.max(1) as f32;
    let thumb_y = track_top + (travel as f32 * frac).round() as i32;
    let hit_left = content_w as i32;
    let hit_right = content_w as i32 + gutter;
    Some(ScrollbarGeometry {
        track_x,
        track_top,
        track_h,
        bar_w,
        thumb_y,
        thumb_h,
        hit_left,
        hit_right,
    })
}

/// 纯函数：从完整预乘画布 `full` 切出 `[scroll_y .. scroll_y + view_h]` 可见切片，
/// 并在带边框贴图的裁切顶/底边缘补一条 1px 中性细线保持收口利落。
pub(super) fn extract_viewport_slice(
    full: &Pixmap,
    scroll_y: i32,
    view_h: u32,
    pad_px: i32,
    show_border: bool,
) -> Option<Pixmap> {
    let (w, full_h) = (full.width(), full.height());
    let vh = view_h.clamp(1, full_h);
    let max_s = full_h.saturating_sub(vh) as i32;
    let sy = scroll_y.clamp(0, max_s) as u32;
    let mut out = Pixmap::new(w, vh)?;
    let row_bytes = w as usize * 4;
    let src = full.data();
    let dst = out.data_mut();
    for row in 0..vh as usize {
        let s_off = (sy as usize + row) * row_bytes;
        let d_off = row * row_bytes;
        dst[d_off..d_off + row_bytes].copy_from_slice(&src[s_off..s_off + row_bytes]);
    }
    apply_slice_border_hairlines(&mut out, sy as i32, full_h, pad_px, show_border);
    Some(out)
}

/// 为滚动视口裁切出的顶/底边缘补一条 1px 中性收口细线（仅带边框贴图生效）。
pub(super) fn apply_slice_border_hairlines(
    pm: &mut Pixmap,
    scroll_y: i32,
    full_h: u32,
    pad_px: i32,
    show_border: bool,
) {
    if !show_border || pad_px <= 0 {
        return;
    }
    let w = pm.width();
    let vh = pm.height();
    if w == 0 || vh == 0 || full_h <= vh {
        return;
    }
    let sy = scroll_y.clamp(0, full_h.saturating_sub(vh) as i32) as u32;
    let bx0 = (pad_px - 1).max(0) as usize;
    let bx1 = (w as i32 - pad_px).clamp(bx0 as i32, w as i32 - 1) as usize;
    let dst = pm.data_mut();
    if sy > 0 {
        for x in bx0..=bx1 {
            let o = x * 4;
            dst[o..o + 4].copy_from_slice(&border::BORDER_COLOR);
        }
    }
    if sy + vh < full_h {
        let last_row = (vh as usize - 1) * w as usize;
        for x in bx0..=bx1 {
            let o = (last_row + x) * 4;
            dst[o..o + 4].copy_from_slice(&border::BORDER_COLOR);
        }
    }
}

/// 纯函数：按需视口切片重采样。
/// 仅从 `original` 中取出与 `[scroll_y .. scroll_y + view_h]` 对应的极小源行带（含上下安全采样边界），
/// 按全局虚拟尺寸 `(virt_w, virt_h)` 的精确亚像素相位重采样出 `(virt_w, view_h)` 切片。
/// - 绝不分配 `virt_w x virt_h` 巨型整图画布（即使 1000x20000 放大到 400% 也仅占视口大小的内存）；
/// - 全局垂直相位连续，单像素滚动零抖动；
/// - `rough == true` 走最近邻快速预览；`rough == false` 缩小时走区域平均，放大时走锐化双线性。
pub(super) fn resample_viewport_slice(
    original: &Pixmap,
    virt_w: u32,
    virt_h: u32,
    scroll_y: i32,
    view_h: u32,
    rough: bool,
) -> Option<Pixmap> {
    let sw = original.width() as usize;
    let sh = original.height() as usize;
    if sw == 0 || sh == 0 || virt_w == 0 || virt_h == 0 || view_h == 0 {
        return None;
    }
    let vw = virt_w as usize;
    let vh_full = virt_h as usize;
    let out_h = view_h.clamp(1, virt_h) as usize;
    let max_s = vh_full.saturating_sub(out_h) as i32;
    let sy0 = scroll_y.clamp(0, max_s) as usize;
    let src_data = original.data();

    // 1:1 原始分辨率快速切片
    if vw == sw && vh_full == sh {
        let row_bytes = vw * 4;
        let mut out = vec![0u8; out_h * row_bytes];
        for r in 0..out_h {
            let s_off = (sy0 + r) * row_bytes;
            let d_off = r * row_bytes;
            out[d_off..d_off + row_bytes].copy_from_slice(&src_data[s_off..s_off + row_bytes]);
        }
        return Pixmap::from_vec(out, IntSize::from_wh(virt_w, out_h as u32)?);
    }

    // 拖拽/滚轮快速最近邻预览切片
    if rough {
        let xs: Vec<usize> = (0..vw)
            .map(|x| ((x as u64 * sw as u64 / vw as u64) as usize).min(sw - 1) * 4)
            .collect();
        let mut out = vec![0u8; out_h * vw * 4];
        for r in 0..out_h {
            let dy = sy0 + r;
            let src_y = ((dy as u64 * sh as u64 / vh_full as u64) as usize).min(sh - 1);
            let src_row = &src_data[src_y * sw * 4..(src_y + 1) * sw * 4];
            let dst_row = &mut out[r * vw * 4..(r + 1) * vw * 4];
            for (x, &so) in xs.iter().enumerate() {
                dst_row[x * 4..x * 4 + 4].copy_from_slice(&src_row[so..so + 4]);
            }
        }
        return Pixmap::from_vec(out, IntSize::from_wh(virt_w, out_h as u32)?);
    }

    // 降采样：区域平均（仅处理可见源行带，输出与完整 box 降采样切片逐像素一致）
    if vw <= sw && vh_full <= sh {
        let band_y0 = ((sy0 as u64 * sh as u64) / vh_full as u64) as usize;
        let band_y1 = (((sy0 + out_h) as u64 * sh as u64) / vh_full as u64)
            .max(band_y0 as u64 + 1)
            .min(sh as u64) as usize;
        let band_h = band_y1 - band_y0;
        let mut mid = vec![0u8; band_h * vw * 4];
        for (bi, src_y) in (band_y0..band_y1).enumerate() {
            let srow = &src_data[src_y * sw * 4..(src_y + 1) * sw * 4];
            let drow = &mut mid[bi * vw * 4..(bi + 1) * vw * 4];
            box_row_rgba(srow, sw, vw, drow);
        }
        let mut out = vec![0u8; out_h * vw * 4];
        for r in 0..out_h {
            let dy = sy0 + r;
            let s_y = ((dy as u64 * sh as u64) / vh_full as u64) as usize;
            let e_y = ((((dy + 1) as u64 * sh as u64) / vh_full as u64) as usize)
                .max(s_y + 1)
                .min(sh);
            let k = (e_y - s_y) as u32;
            let dst_row = &mut out[r * vw * 4..(r + 1) * vw * 4];
            let rel_s = s_y.saturating_sub(band_y0);
            let rel_e = e_y.saturating_sub(band_y0).min(band_h);
            for x in 0..vw {
                let mut acc = [0u32; 4];
                for bi in rel_s..rel_e {
                    let o = (bi * vw + x) * 4;
                    for c in 0..4 {
                        acc[c] += u32::from(mid[o + c]);
                    }
                }
                for c in 0..4 {
                    dst_row[x * 4 + c] = (acc[c] / k) as u8;
                }
            }
        }
        return Pixmap::from_vec(out, IntSize::from_wh(virt_w, out_h as u32)?);
    }

    // 放大（或混合尺度）：两遍可分离锐化双线性，仅在可见源行带（上下扩 2 源行）上做水平插值，
    // 垂直权重严格按全局虚拟坐标 `(sy0 + r)` 计算，保证与全图重采样逐像素同相、零滚动抖动。
    let kx = vw as f64 / sw as f64;
    let ky = vh_full as f64 / sh as f64;
    let xs: Vec<(usize, u32)> = (0..vw)
        .map(|d| {
            let u = ((d as f64 + 0.5) / kx - 0.5).max(0.0);
            let i = (u.floor() as usize).min(sw - 1);
            let f = ((u - i as f64 - 0.5) * kx.max(1.0) + 0.5).clamp(0.0, 1.0);
            (i, if i + 1 < sw { (f * 256.0) as u32 } else { 0 })
        })
        .collect();
    let ys: Vec<(usize, u32)> = (0..out_h)
        .map(|r| {
            let dy = sy0 + r;
            let u = ((dy as f64 + 0.5) / ky - 0.5).max(0.0);
            let i = (u.floor() as usize).min(sh - 1);
            let f = ((u - i as f64 - 0.5) * ky.max(1.0) + 0.5).clamp(0.0, 1.0);
            (i, if i + 1 < sh { (f * 256.0) as u32 } else { 0 })
        })
        .collect();

    let min_sy = ys.first().map_or(0, |&(i, _)| i);
    let max_sy = ys.last().map_or(0, |&(i, wy)| if wy > 0 { i + 1 } else { i });
    let band_y0 = min_sy.saturating_sub(2);
    let band_y1 = (max_sy + 3).min(sh);
    let band_h = band_y1.saturating_sub(band_y0).max(1);

    // 水平 pass（保存 8.8 定点 u16，保留完整插值精度）
    let mut hbuf = vec![0u16; band_h * vw * 4];
    for (bi, src_y) in (band_y0..band_y1).enumerate() {
        let srow = &src_data[src_y * sw * 4..(src_y + 1) * sw * 4];
        let hrow = &mut hbuf[bi * vw * 4..(bi + 1) * vw * 4];
        for (x, &(sx, wx)) in xs.iter().enumerate() {
            let a = sx * 4;
            let b = if wx > 0 { a + 4 } else { a };
            let inv = 256 - wx;
            let dst_o = x * 4;
            for c in 0..4 {
                hrow[dst_o + c] = (u32::from(srow[a + c]) * inv + u32::from(srow[b + c]) * wx) as u16;
            }
        }
    }

    // 垂直 pass
    let mut out = vec![0u8; out_h * vw * 4];
    let stride = vw * 4;
    for (r, &(sy, wy)) in ys.iter().enumerate() {
        let bi0 = sy.saturating_sub(band_y0).min(band_h - 1);
        let r0 = &hbuf[bi0 * stride..(bi0 + 1) * stride];
        let dst_row = &mut out[r * stride..(r + 1) * stride];
        if wy == 0 {
            for i in 0..stride {
                dst_row[i] = ((u32::from(r0[i]) * 256 + 32768) >> 16) as u8;
            }
        } else {
            let bi1 = (sy + 1).saturating_sub(band_y0).min(band_h - 1);
            let r1 = &hbuf[bi1 * stride..(bi1 + 1) * stride];
            let inv = 256 - wy;
            for i in 0..stride {
                dst_row[i] = ((u32::from(r0[i]) * inv + u32::from(r1[i]) * wy + 32768) >> 16) as u8;
            }
        }
    }
    Pixmap::from_vec(out, IntSize::from_wh(virt_w, out_h as u32)?)
}

fn box_row_rgba(src: &[u8], n: usize, m: usize, dst: &mut [u8]) {
    let mut s = 0usize;
    for d in 0..m {
        let e = ((((d + 1) as u64 * n as u64) / m as u64) as usize).max(s + 1).min(n);
        let mut acc = [0u32; 4];
        for i in s..e {
            for c in 0..4 {
                acc[c] += u32::from(src[i * 4 + c]);
            }
        }
        let k = (e - s) as u32;
        for c in 0..4 {
            dst[d * 4 + c] = (acc[c] / k) as u8;
        }
        s = e;
    }
}

/// 纯函数：在画布右侧追加完全透明（RGBA 全 0）的外置滑槽区域，原图像素 `[0 .. src.width()]` 逐字节无损保留。
pub(super) fn extend_pixmap_right_transparent(src: &Pixmap, target_w: u32) -> Option<Pixmap> {
    let (sw, sh) = (src.width(), src.height());
    if target_w <= sw {
        return Some(src.clone());
    }
    let mut out = Pixmap::new(target_w, sh)?;
    let s_row = sw as usize * 4;
    let d_row = target_w as usize * 4;
    let sdata = src.data();
    let ddata = out.data_mut();
    for y in 0..sh as usize {
        ddata[y * d_row..y * d_row + s_row].copy_from_slice(&sdata[y * s_row..(y + 1) * s_row]);
    }
    Some(out)
}

/// 在可见视口帧外置右槽 `[content_w .. window_w]` 内叠画独立悬浮胶囊滚动条：
/// - 滚轮/空闲浮现态：仅画 3px 极细圆角胶囊，无轨道背景，克制无存在感；
/// - 悬停或拖拽态：舒展为 5px 暖陶土强调色胶囊，并配轻柔半透明圆角胶囊轨道。
pub(super) fn draw_scrollbar_overlay(
    pm: &mut Pixmap,
    geom: ScrollbarGeometry,
    alpha: f32,
    hovered: bool,
    dragging: bool,
    palette: &Palette,
) {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.01 {
        return;
    }
    let active = hovered || dragging;

    // 1) 仅在直接悬停或拖拽时显示柔和半透明胶囊轨道，保证零内容遮挡与清晰抓取范围
    if active {
        let track_rect = SelRect {
            x: (geom.track_x - 1).max(geom.hit_left + 1),
            y: (geom.track_top - 1).max(0),
            w: geom.bar_w + 2,
            h: geom.track_h + 2,
        };
        let track_r = track_rect.w as f32 * 0.5;
        let track_fill_a = if dragging { 132.0 } else { 108.0 };
        let track_border_a = if dragging { 128.0 } else { 96.0 };
        if let Some(path) = rounded_path(track_rect, track_r) {
            pm.fill_path(
                &path,
                &paint_of([
                    palette.bg[0],
                    palette.bg[1],
                    palette.bg[2],
                    (track_fill_a * a).round() as u8,
                ]),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
            let stroke = Stroke {
                width: 1.0,
                ..Default::default()
            };
            pm.stroke_path(
                &path,
                &paint_of([
                    palette.border[0],
                    palette.border[1],
                    palette.border[2],
                    (track_border_a * a).round() as u8,
                ]),
                &stroke,
                Transform::identity(),
                None,
            );
        }
    }

    // 2) 圆角胶囊滑块：常规/滚轮为 3px 克制暖墨/象牙，悬停或拖拽为 5px 暖陶土强调色
    let thumb_rect = SelRect {
        x: geom.track_x,
        y: geom.thumb_y,
        w: geom.bar_w,
        h: geom.thumb_h,
    };
    let thumb_r = geom.bar_w as f32 * 0.5;
    let thumb_color = if dragging {
        [
            palette.accent[0],
            palette.accent[1],
            palette.accent[2],
            (246.0 * a).round() as u8,
        ]
    } else if hovered {
        [
            palette.accent[0],
            palette.accent[1],
            palette.accent[2],
            (224.0 * a).round() as u8,
        ]
    } else {
        [
            palette.text[0],
            palette.text[1],
            palette.text[2],
            (156.0 * a).round() as u8,
        ]
    };
    if let Some(path) = rounded_path(thumb_rect, thumb_r) {
        pm.fill_path(
            &path,
            &paint_of(thumb_color),
            FillRule::Winding,
            Transform::identity(),
            None,
        );
        let rim = Stroke {
            width: 0.75,
            ..Default::default()
        };
        let rim_a = if active { 112.0 } else { 96.0 };
        pm.stroke_path(
            &path,
            &paint_of([palette.bg[0], palette.bg[1], palette.bg[2], (rim_a * a).round() as u8]),
            &rim,
            Transform::identity(),
            None,
        );
    }
}

/// 在分层窗口 BGRA 缓冲的外置滚槽命中条内填入视觉不可见的 `alpha >= 1`（仅在滚动条已显形时调用），
/// 防止鼠标跨过 3px 空气间隙进入独立滑块时被 Win32 分层窗口 `alpha=0` 穿透误触发 `WM_MOUSELEAVE`。
/// 滚动条隐藏时绝不调用本函数，保持外槽 100% 透明且完全点击穿透。
pub(super) fn prime_bgra_scrollbar_hit_strip(bgra: &mut [u8], fw: u32, fh: u32, geom: ScrollbarGeometry) {
    let x0 = geom.hit_left.clamp(0, fw as i32) as usize;
    let x1 = geom.hit_right.clamp(x0 as i32, fw as i32) as usize;
    let y0 = geom.track_top.saturating_sub(2).clamp(0, fh as i32) as usize;
    let y1 = (geom.track_top + geom.track_h + 2).clamp(y0 as i32, fh as i32) as usize;
    let stride = fw as usize * 4;
    for y in y0..y1 {
        let row = y * stride;
        for x in x0..x1 {
            let a_idx = row + x * 4 + 3;
            if a_idx < bgra.len() && bgra[a_idx] == 0 {
                bgra[a_idx] = 1;
            }
        }
    }
}

fn client_animations_enabled() -> bool {
    let mut enabled: i32 = 1;
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut enabled as *mut i32 as *mut core::ffi::c_void),
            Default::default(),
        )
        .is_ok()
    };
    !ok || enabled != 0
}

impl PinWindow {
    /// 当前是否属于超长贴图（即使缩小到不再出现滚动条，依然保持超长贴图身份与滚轮契约；折叠态返回 `false`）。
    pub(super) fn is_tall_pin(&self) -> bool {
        !self.is_collapsed() && self.scroll.height_cap.is_some()
    }

    /// 当前是否处于垂直滚动视口模式（折叠为缩略图时返回 `false`）。
    pub(super) fn is_scrollable(&self) -> bool {
        !self.is_collapsed() && self.scroll.max_scroll_y > 0
    }

    pub(super) fn dpi_scale(&self) -> f32 {
        let dpi = unsafe { GetDpiForWindow(self.hwnd()) };
        if dpi == 0 { 1.0 } else { (dpi as f32 / 96.0).max(1.0) }
    }

    /// 外置独立滚动条透明槽宽（物理像素）；非滚动状态恒为 `0`。
    pub(super) fn rail_gutter(&self) -> u32 {
        if self.is_scrollable() {
            rail_gutter_px(self.dpi_scale())
        } else {
            0
        }
    }

    /// 逻辑完整缩放后图像尺寸 `(virtual_w, virtual_h)`（含边框留白，不含外置滚动条槽）。
    pub(super) fn virtual_size(&self) -> (u32, u32) {
        if self.is_collapsed() {
            return (self.scaled.width(), self.scaled.height());
        }
        if self.scroll.is_sliced_active(&self.scaled, &self.original) {
            (self.scroll.virtual_w.max(1), self.scroll.virtual_h.max(1))
        } else {
            (self.scaled.width().max(1), self.scaled.height().max(1))
        }
    }

    /// 贴图底图尺寸变化后（旋转 / 裁切 / 重置 / 编辑写回），按所在显示器工作区重算 `PinScroll` 与目标缩放帧，
    /// 避免超高图被 4096 硬截断压扁或把整张超高窗口铺出屏幕。返回实际分层窗口尺寸 `(win_w, view_h)`。
    pub(super) fn resync_viewport_for_new_original(&mut self, target_scale: f32) -> Option<(u32, u32)> {
        let mut r = RECT::default();
        let (ax, ay) = unsafe {
            if GetWindowRect(self.hwnd(), &mut r).is_ok() {
                ((r.left + r.right) / 2, (r.top + r.bottom) / 2)
            } else {
                (0, 0)
            }
        };
        let (_, _, work_w, work_h) = super::arrange::monitor_work_area_at(ax, ay);
        let fit = compute_initial_viewport_fit(self.original.width(), self.original.height(), work_w, work_h);
        self.scroll = PinScroll::from_fit(fit);
        let (w, h) = clamped_size_for_pin(
            self.original.width(),
            self.original.height(),
            target_scale,
            fit.is_scrollable(),
        );
        if !self.apply_virtual_scale_frame(w, h, false) {
            return None;
        }
        Some(self.viewport_window_size())
    }

    /// 将目标窗口左上角钳位到锚点所在显示器的工作区内（防止超长贴图变换/裁切后飞出屏幕）。
    pub(super) fn clamp_pos_to_work_area(x: i32, y: i32, w: i32, h: i32, anchor_x: i32, anchor_y: i32) -> (i32, i32) {
        let (wl, wt, ww, wh) = super::arrange::monitor_work_area_at(anchor_x, anchor_y);
        let max_x = (wl + ww - w).max(wl);
        let max_y = (wt + wh - h).max(wt);
        (x.clamp(wl, max_x), y.clamp(wt, max_y))
    }

    /// 实际可见内容视口尺寸 `(content_w, view_h)`，严格不含外置滚动条槽宽。
    pub(super) fn content_view_size(&self) -> (u32, u32) {
        if self.is_collapsed() {
            return (self.scaled.width(), self.scaled.height());
        }
        let (vw, vh_full) = self.virtual_size();
        if self.is_scrollable() {
            (vw, self.scroll.viewport_h.clamp(1, vh_full))
        } else {
            (vw, vh_full)
        }
    }

    /// 实际可见内容视口尺寸 `(content_w, view_h)`（供 OCR/ROI/角标/轻提示共用，绝不含外置滚动条槽）。
    pub(super) fn viewport_size(&self) -> (u32, u32) {
        self.content_view_size()
    }

    /// 分层窗口实际像素尺寸 `(content_w + rail_gutter, view_h)`。
    pub(super) fn viewport_window_size(&self) -> (u32, u32) {
        let (cw, vh) = self.content_view_size();
        (cw + self.rail_gutter(), vh)
    }

    /// 当前垂直滚动像素偏移（非滚动模式下恒为 `0`）。
    pub(super) fn viewport_scroll_y(&self) -> i32 {
        if self.is_scrollable() { self.scroll.scroll_y } else { 0 }
    }

    /// 检测外部模块（编辑写回、滤镜重置、旋转、ROI 裁切等）是否替换了 `self.scaled` / `self.original`，
    /// 若已替换则退出按需切片模式并同步逻辑虚拟尺寸。
    pub(super) fn sync_virtual_from_scaled_if_external(&mut self) {
        if self.is_collapsed() {
            return;
        }
        if !self.scroll.is_sliced_active(&self.scaled, &self.original) {
            let (w, h) = (self.scaled.width().max(1), self.scaled.height().max(1));
            self.scroll.clear_sliced_mode(w, h);
        }
    }

    /// 按需切片模式下刷新 `self.scaled` 缓存：仅在虚拟尺寸、滚动位置、视口高度或预览质量变化时重采样，
    /// 60fps 滚动条淡入淡出与悬停重绘零重复重采样。
    pub(super) fn refresh_viewport_slice_cache(&mut self) {
        if self.is_collapsed() || !self.scroll.is_sliced_active(&self.scaled, &self.original) {
            return;
        }
        let vw = self.scroll.virtual_w.max(1);
        let vh_full = self.scroll.virtual_h.max(1);
        let view_h = self.scroll.viewport_h.clamp(1, vh_full);
        let sy = self.viewport_scroll_y();
        let rough = self.scroll.sliced_rough;
        let key = (vw, vh_full, sy, view_h, rough);
        if self.scroll.sliced_cache_key == Some(key) {
            return;
        }
        if let Some(slice) = resample_viewport_slice(&self.original, vw, vh_full, sy, view_h, rough) {
            self.scaled = slice;
            self.scroll.sliced_cache_key = Some(key);
            self.scroll.mark_sliced_cache(&self.scaled, &self.original);
        }
    }

    /// 返回当前窗口可见内容区切片 `(content_w, view_h)`（供 OCR 合成与上屏复用，绝不含外置滚动槽）。
    pub(super) fn visible_slice_pixmap(&self) -> Option<Pixmap> {
        if self.is_collapsed() {
            return Some(self.scaled.clone());
        }
        if self.scroll.is_sliced_active(&self.scaled, &self.original) {
            let mut out = self.scaled.clone();
            if self.is_scrollable() {
                let pad_px = (self.pad as f32 * self.scale()).round() as i32;
                apply_slice_border_hairlines(
                    &mut out,
                    self.scroll.scroll_y,
                    self.scroll.virtual_h,
                    pad_px,
                    self.show_border,
                );
            }
            return Some(out);
        }
        if !self.is_scrollable() {
            return Some(self.scaled.clone());
        }
        let pad_px = (self.pad as f32 * self.scale()).round() as i32;
        extract_viewport_slice(
            &self.scaled,
            self.scroll.scroll_y,
            self.scroll.viewport_h,
            pad_px,
            self.show_border,
        )
    }

    pub(super) fn scrollbar_geometry(&self) -> Option<ScrollbarGeometry> {
        if !self.is_scrollable() {
            return None;
        }
        let (cw, vh) = self.content_view_size();
        let (_, content_h) = self.virtual_size();
        let active = self.scroll.bar_hovered || self.scroll.thumb_drag.is_some();
        compute_scrollbar_geometry(
            cw,
            vh,
            content_h,
            self.scroll.scroll_y,
            self.scroll.max_scroll_y,
            self.dpi_scale(),
            active,
        )
    }

    pub(super) fn scroll_wants_arrow_cursor(&self, x: i32, y: i32) -> bool {
        if self.scroll.thumb_drag.is_some() {
            return true;
        }
        self.scrollbar_geometry().is_some_and(|g| g.hit_strip(x, y))
    }

    /// 滚动模式下检测边缘缩放命中：右缘严格命中截图真实右边 `[content_w - mx_right .. content_w)`，
    /// 外置滚槽 `[content_w .. window_w]` 绝不触发缩放，与滚动条拖拽彻底隔离。
    pub(super) fn hit_scrollable_resize_edge(&self, x: i32, y: i32) -> Option<ResizeEdge> {
        if self.locked || self.is_collapsed() {
            return None;
        }
        let (cw, vh) = self.content_view_size();
        let w = cw as i32;
        let h = vh as i32;
        if w < 24 || h < 24 || x < 0 || y < 0 || x >= w || y >= h {
            return None;
        }
        let off = (self.pad as f32 * self.scale()).round() as i32;
        let mx = (off + EDGE_HIT_PX).min(w / 4).max(EDGE_HIT_PX.min(w / 3));
        let my = (off + EDGE_HIT_PX).min(h / 4).max(EDGE_HIT_PX.min(h / 3));
        let left = x < mx;
        let right = x >= w - mx;
        let top = y < my;
        let bottom = y >= h - my;
        match (left, right, top, bottom) {
            (true, _, true, _) => Some(ResizeEdge::TopLeft),
            (_, true, true, _) => Some(ResizeEdge::TopRight),
            (true, _, _, true) => Some(ResizeEdge::BottomLeft),
            (_, true, _, true) => Some(ResizeEdge::BottomRight),
            (true, _, _, _) => Some(ResizeEdge::Left),
            (_, true, _, _) => Some(ResizeEdge::Right),
            (_, _, true, _) => Some(ResizeEdge::Top),
            (_, _, _, true) => Some(ResizeEdge::Bottom),
            _ => None,
        }
    }

    pub(super) fn start_scrollable_resize(&mut self, edge: ResizeEdge, start_cursor: (i32, i32), start_rect: RECT) {
        let (cw, vh) = self.content_view_size();
        self.scroll.resizing = Some(ScrollableResizeDrag {
            edge,
            start_cursor,
            start_rect,
            start_content_w: cw,
            start_view_h: vh,
            start_was_scrollable: self.is_scrollable(),
        });
    }

    /// 超长贴图边缘拖拽：滚动中上/下边调节视口高度，左/右与四角（及未溢出时上下边）按比例缩放并保持视口限高。
    pub(super) fn update_scrollable_resize(&mut self, cx: i32, cy: i32) {
        let Some(drag) = self.scroll.resizing else {
            return;
        };
        let dx = cx - drag.start_cursor.0;
        let dy = cy - drag.start_cursor.1;
        let sr = drag.start_rect;
        if matches!(drag.edge, ResizeEdge::Top | ResizeEdge::Bottom) && drag.start_was_scrollable {
            let raw_h = if drag.edge == ResizeEdge::Bottom {
                drag.start_view_h as i32 + dy
            } else {
                drag.start_view_h as i32 - dy
            };
            let max_h = self.virtual_size().1;
            let next_h = raw_h.clamp(MIN_VIEWPORT_H.min(max_h) as i32, max_h as i32) as u32;
            let vh = self.scroll.set_viewport_cap(next_h, max_h);
            let nt = if drag.edge == ResizeEdge::Top {
                sr.bottom - vh as i32
            } else {
                sr.top
            };
            self.move_to.set(Some((sr.left, nt)));
            let _ = self.rebind();
            return;
        }

        let sw = drag.start_content_w.max(1) as f32;
        let sh = drag.start_view_h.max(1) as f32;
        let ow = self.original.width().max(1) as f32;
        let oh = self.original.height().max(1) as f32;
        let target_scale = match drag.edge {
            ResizeEdge::Left | ResizeEdge::TopLeft | ResizeEdge::BottomLeft => (sw - dx as f32) / ow,
            ResizeEdge::Top => (sh - dy as f32) / oh,
            ResizeEdge::Bottom => (sh + dy as f32) / oh,
            _ => (sw + dx as f32) / ow,
        };
        let (nw, nh) = clamped_size_for_pin(
            self.original.width(),
            self.original.height(),
            target_scale,
            self.scroll.height_cap.is_some(),
        );
        let (cur_w, cur_h) = self.virtual_size();
        if nw == cur_w && nh == cur_h {
            return;
        }
        if self.ocr_active() {
            self.clear_ocr();
        }
        if !self.apply_virtual_scale_frame(nw, nh, true) {
            return;
        }
        self.preview_dirty = true;
        let (_, vh) = self.content_view_size();
        let (win_w, _) = self.viewport_window_size();
        let content_right = sr.left + drag.start_content_w as i32;
        let nl = match drag.edge {
            ResizeEdge::Left | ResizeEdge::TopLeft | ResizeEdge::BottomLeft => content_right - nw as i32,
            ResizeEdge::Top | ResizeEdge::Bottom => sr.left + (drag.start_content_w as i32 - nw as i32) / 2,
            _ => sr.left,
        };
        let nt = match drag.edge {
            ResizeEdge::Top | ResizeEdge::TopLeft | ResizeEdge::TopRight => sr.bottom - vh as i32,
            _ => sr.top,
        };
        self.move_to.set(Some((nl, nt)));
        unsafe {
            let _ = SetWindowPos(
                self.hwnd(),
                Some(self.topmost_hwnd()),
                nl,
                nt,
                win_w as i32,
                vh as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        let _ = self.rebind();
    }

    pub(super) fn finish_scrollable_resize(&mut self) {
        if self.scroll.resizing.take().is_some() {
            self.finalize_preview();
        }
    }

    /// 滚轮滚动视口并唤出外置细滚动条。
    pub(super) fn scroll_by_wheel(&mut self, delta: i16) {
        if !self.is_scrollable() {
            return;
        }
        let next = apply_wheel_delta(self.scroll.scroll_y, self.scroll.max_scroll_y, delta);
        self.apply_scroll_target(next);
    }

    /// 键盘相对偏移滚动（方向键 / PageUp / PageDown）。
    pub(super) fn scroll_by_pixels(&mut self, delta_y: i32) {
        if !self.is_scrollable() {
            return;
        }
        let next = self
            .scroll
            .scroll_y
            .saturating_add(delta_y)
            .clamp(0, self.scroll.max_scroll_y);
        self.apply_scroll_target(next);
    }

    /// 键盘绝对定位滚动（Home / End）。
    pub(super) fn scroll_to(&mut self, target_y: i32) {
        if !self.is_scrollable() {
            return;
        }
        let next = target_y.clamp(0, self.scroll.max_scroll_y);
        self.apply_scroll_target(next);
    }

    fn apply_scroll_target(&mut self, next_y: i32) {
        let changed = next_y != self.scroll.scroll_y;
        self.scroll.scroll_y = next_y;
        self.reveal_scrollbar();
        if changed || self.scroll.bar_alpha > 0.01 {
            let _ = self.rebind();
        }
    }

    fn reveal_scrollbar(&mut self) {
        self.scroll.bar_target = 1.0;
        self.scroll.last_activity = Some(Instant::now());
        if !client_animations_enabled() {
            self.scroll.bar_alpha = 1.0;
            if !self.scroll.in_right_zone && self.scroll.thumb_drag.is_none() {
                unsafe {
                    let _ = SetTimer(Some(self.hwnd()), TIMER_SCROLL_FADE, IDLE_HIDE_MS as u32, None);
                }
            } else {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_SCROLL_FADE);
                }
            }
            return;
        }
        if self.scroll.bar_alpha < 0.999 {
            unsafe {
                let _ = SetTimer(Some(self.hwnd()), TIMER_SCROLL_FADE, FADE_TICK_MS, None);
            }
        } else if !self.scroll.in_right_zone && self.scroll.thumb_drag.is_none() {
            unsafe {
                let _ = SetTimer(Some(self.hwnd()), TIMER_SCROLL_FADE, IDLE_HIDE_MS as u32, None);
            }
        } else {
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_SCROLL_FADE);
            }
        }
    }

    fn schedule_idle_fade_out(&self) {
        let rem = self
            .scroll
            .last_activity
            .map(|at| {
                Duration::from_millis(IDLE_HIDE_MS)
                    .saturating_sub(at.elapsed())
                    .as_millis()
                    .clamp(16, IDLE_HIDE_MS as u128) as u32
            })
            .unwrap_or(IDLE_HIDE_MS as u32);
        unsafe {
            let _ = SetTimer(Some(self.hwnd()), TIMER_SCROLL_FADE, rem, None);
        }
    }

    fn arm_track_mouse_leave(&mut self) {
        if self.scroll.tracking_leave {
            return;
        }
        let mut tme = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: self.hwnd(),
            dwHoverTime: 0,
        };
        if unsafe { TrackMouseEvent(&mut tme).is_ok() } {
            self.scroll.tracking_leave = true;
        }
    }

    fn cursor_in_right_approach_zone(&self, x: i32, y: i32) -> bool {
        let (cw, vh) = self.content_view_size();
        let (ww, _) = self.viewport_window_size();
        in_right_approach_zone(x, y, cw, ww, vh, self.dpi_scale())
    }

    /// `WM_LBUTTONDOWN` 处理外置滚动条滑块与轨道点击；命中时消费事件返回 `true`。
    pub(super) fn on_scroll_lbutton_down(&mut self, x: i32, y: i32) -> bool {
        let Some(geom) = self.scrollbar_geometry() else {
            return false;
        };
        if !geom.hit_strip(x, y) {
            return false;
        }
        self.scroll.in_right_zone = true;
        self.scroll.bar_hovered = true;
        self.scroll.bar_target = 1.0;
        self.scroll.bar_alpha = 1.0;
        self.scroll.last_activity = Some(Instant::now());
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_SCROLL_FADE);
            let _ = SetCapture(self.hwnd());
        }
        if geom.hit_thumb(x, y) {
            self.scroll.thumb_drag = Some((y, self.scroll.scroll_y));
        } else {
            let jumped = track_click_to_scroll_y(y, geom, self.scroll.max_scroll_y);
            self.scroll.scroll_y = jumped;
            self.scroll.thumb_drag = Some((y, jumped));
        }
        let _ = self.rebind();
        true
    }

    /// `WM_MOUSEMOVE` 处理滑块拖拽、右侧接近区唤出与直接悬停展开；正在拖拽滑块时返回 `true` 消费消息。
    /// 悬停主图主体（`x < content_w - 24*k`）绝不唤出滚动条。
    pub(super) fn on_scroll_mouse_move(&mut self, x: i32, y: i32, lbutton_down: bool) -> bool {
        if !self.is_scrollable() {
            return false;
        }
        if let Some((start_y, start_scroll)) = self.scroll.thumb_drag {
            if !lbutton_down {
                self.finish_thumb_drag();
                return true;
            }
            if let Some(geom) = self.scrollbar_geometry() {
                let next = drag_delta_to_scroll_y(start_scroll, y - start_y, self.scroll.max_scroll_y, geom.travel());
                if next != self.scroll.scroll_y {
                    self.scroll.scroll_y = next;
                    let _ = self.rebind();
                }
            }
            return true;
        }

        self.arm_track_mouse_leave();
        let in_right = self.cursor_in_right_approach_zone(x, y);
        let hovered = in_right && self.scrollbar_geometry().is_some_and(|g| g.hit_strip(x, y));
        let was_in_right = self.scroll.in_right_zone;
        let hover_changed = hovered != self.scroll.bar_hovered;
        self.scroll.in_right_zone = in_right;
        self.scroll.bar_hovered = hovered;

        if in_right {
            let need_fade_in = self.scroll.bar_target < 0.999 || self.scroll.bar_alpha < 0.999;
            self.reveal_scrollbar();
            if hover_changed || (need_fade_in && self.scroll.bar_alpha >= 0.999) {
                let _ = self.rebind();
            }
        } else {
            if was_in_right && (self.scroll.bar_alpha > 0.01 || self.scroll.bar_target > 0.0) {
                self.scroll.last_activity = Some(Instant::now());
                self.schedule_idle_fade_out();
            }
            if hover_changed {
                let _ = self.rebind();
            }
        }
        false
    }

    pub(super) fn on_scroll_lbutton_up(&mut self) -> bool {
        if self.scroll.thumb_drag.is_none() {
            return false;
        }
        self.finish_thumb_drag();
        true
    }

    pub(super) fn on_scroll_capture_changed(&mut self) {
        if self.scroll.thumb_drag.take().is_some() {
            if !self.scroll.in_right_zone {
                self.scroll.bar_hovered = false;
                self.scroll.last_activity = Some(Instant::now());
                self.schedule_idle_fade_out();
            }
            let _ = self.rebind();
        }
        self.scroll.resizing = None;
    }

    fn finish_thumb_drag(&mut self) {
        self.scroll.thumb_drag = None;
        unsafe {
            let _ = ReleaseCapture();
        }
        // `SetCapture` 期间鼠标移出窗口可能不会补发 `WM_MOUSELEAVE`，释放捕获后主动核对光标位置
        let (inside, in_right) = unsafe {
            let mut pt = POINT::default();
            let mut r = RECT::default();
            if GetCursorPos(&mut pt).is_ok() && GetWindowRect(self.hwnd(), &mut r).is_ok() {
                let in_win = pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom;
                if in_win {
                    let cx = pt.x - r.left;
                    let cy = pt.y - r.top;
                    let right = self.cursor_in_right_approach_zone(cx, cy);
                    self.scroll.in_right_zone = right;
                    self.scroll.bar_hovered = right && self.scrollbar_geometry().is_some_and(|g| g.hit_strip(cx, cy));
                    (true, right)
                } else {
                    self.scroll.in_right_zone = false;
                    self.scroll.bar_hovered = false;
                    (false, false)
                }
            } else {
                self.scroll.in_right_zone = false;
                self.scroll.bar_hovered = false;
                (false, false)
            }
        };
        self.scroll.tracking_leave = false;
        if inside {
            self.arm_track_mouse_leave();
        }
        if !in_right {
            self.scroll.last_activity = Some(Instant::now());
            self.schedule_idle_fade_out();
        }
        let _ = self.rebind();
    }

    pub(super) fn on_scroll_mouse_leave(&mut self) {
        self.scroll.tracking_leave = false;
        let was_hovered = self.scroll.bar_hovered;
        let was_in_right = self.scroll.in_right_zone;
        self.scroll.bar_hovered = false;
        self.scroll.in_right_zone = false;
        if !self.is_scrollable() || self.scroll.thumb_drag.is_some() {
            return;
        }
        if self.scroll.bar_alpha <= 0.01 && self.scroll.bar_target <= 0.0 {
            return;
        }
        if was_in_right {
            self.scroll.last_activity = Some(Instant::now());
        }
        self.schedule_idle_fade_out();
        if was_hovered {
            let _ = self.rebind();
        }
    }

    pub(super) fn on_scroll_fade_tick(&mut self) {
        if !self.is_scrollable() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_SCROLL_FADE);
            }
            self.scroll.bar_alpha = 0.0;
            self.scroll.bar_target = 0.0;
            return;
        }
        if self.scroll.thumb_drag.is_some() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_SCROLL_FADE);
            }
            if self.scroll.bar_alpha < 0.999 {
                self.scroll.bar_alpha = 1.0;
                let _ = self.rebind();
            }
            return;
        }

        // 光标不在右侧触发区时，到达 650ms 空闲时限后平滑淡出至 0
        if !self.scroll.in_right_zone
            && self.scroll.bar_target > 0.0
            && let Some(at) = self.scroll.last_activity
        {
            let idle = Duration::from_millis(IDLE_HIDE_MS);
            if at.elapsed() >= idle {
                self.scroll.bar_target = 0.0;
            } else if (self.scroll.bar_alpha - self.scroll.bar_target).abs() < 0.01 {
                self.schedule_idle_fade_out();
                return;
            }
        }

        let prev = self.scroll.bar_alpha;
        let next = step_fade_alpha(prev, self.scroll.bar_target, client_animations_enabled());
        self.scroll.bar_alpha = next;

        let settled = (next - self.scroll.bar_target).abs() < 0.005;
        if settled {
            self.scroll.bar_alpha = self.scroll.bar_target;
            if self.scroll.bar_target <= 0.0 || self.scroll.in_right_zone {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_SCROLL_FADE);
                }
            } else {
                self.schedule_idle_fade_out();
            }
        } else {
            unsafe {
                let _ = SetTimer(Some(self.hwnd()), TIMER_SCROLL_FADE, FADE_TICK_MS, None);
            }
        }

        if (self.scroll.bar_alpha - prev).abs() > 0.001 {
            let _ = self.rebind();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pin::scale;
    use crate::theme::{DARK, LIGHT};

    #[test]
    fn non_tall_pin_stays_unscrolled_at_original_size() {
        // 800x600 在 1920x1040 工作区（88% = 915px）内：不缩放、不滚动
        let fit = compute_initial_viewport_fit(800, 600, 1920, 1040);
        assert_eq!(fit.scaled_w, 800);
        assert_eq!(fit.scaled_h, 600);
        assert_eq!(fit.viewport_h, 600);
        assert_eq!(fit.height_cap, None);
        assert_eq!(fit.max_scroll_y, 0);
        assert!(!fit.is_scrollable());

        // 恰好等于 88% 阈值也不开启滚动
        let exact = compute_initial_viewport_fit(500, 915, 1920, 1040);
        assert!(!exact.is_scrollable());
        assert_eq!(exact.viewport_h, 915);
    }

    #[test]
    fn super_tall_pin_clamps_viewport_height_to_88_percent_and_keeps_full_width() {
        // 800x3600 长截图在 1920x1040 工作区：保持 100% 宽度 800，视口限高 915（<=88%）
        let fit = compute_initial_viewport_fit(800, 3600, 1920, 1040);
        assert_eq!(fit.scaled_w, 800);
        assert_eq!(fit.scaled_h, 3600);
        assert_eq!(fit.viewport_h, 915);
        assert_eq!(fit.height_cap, Some(915));
        assert_eq!(fit.max_scroll_y, 3600 - 915);
        assert!(fit.is_scrollable());
    }

    #[test]
    fn wide_and_tall_pin_fits_work_width_then_clamps_viewport_height() {
        // 2400x6000 在 1920x1040 工作区：先按宽缩至 1920x4800，再按 88% 限高 915 启用滚动
        let fit = compute_initial_viewport_fit(2400, 6000, 1920, 1040);
        assert_eq!(fit.scaled_w, 1920);
        assert_eq!(fit.scaled_h, 4800);
        assert_eq!(fit.viewport_h, 915);
        assert_eq!(fit.max_scroll_y, 4800 - 915);
        assert!(fit.is_scrollable());
    }

    #[test]
    fn wheel_and_thumb_drag_clamp_cleanly_within_bounds() {
        let max_s = 1200;
        // 向下滚动（负 delta）增加 scroll_y
        assert_eq!(apply_wheel_delta(0, max_s, -120), WHEEL_SCROLL_STEP_PX);
        // 向上滚动（正 delta）减少 scroll_y 并钳位到 0
        assert_eq!(apply_wheel_delta(40, max_s, 120), 0);
        // 滚到底部钳位到 max_scroll_y
        assert_eq!(apply_wheel_delta(1180, max_s, -120), max_s);
        // 精细触控板微小 delta 仍产生至少 1px 滚动
        assert_eq!(apply_wheel_delta(100, max_s, -1), 101);
        assert_eq!(apply_wheel_delta(100, max_s, 1), 99);

        // 滑块拖拽：行程 400px 对应 1200px 内容
        assert_eq!(drag_delta_to_scroll_y(0, 100, max_s, 400), 300);
        assert_eq!(drag_delta_to_scroll_y(300, -500, max_s, 400), 0);
        assert_eq!(drag_delta_to_scroll_y(300, 500, max_s, 400), max_s);

        // 轨道点击跳转
        let geom = compute_scrollbar_geometry(600, 800, 2000, 0, max_s, 1.0, true).unwrap();
        assert_eq!(track_click_to_scroll_y(geom.track_top, geom, max_s), 0);
        assert_eq!(
            track_click_to_scroll_y(geom.track_top + geom.track_h, geom, max_s),
            max_s
        );
        let mid = track_click_to_scroll_y(geom.track_top + geom.track_h / 2, geom, max_s);
        assert!((mid - max_s / 2).abs() <= 4, "轨道中点点击应接近中段：{mid}");
    }

    #[test]
    fn detached_scrollbar_never_overlaps_content_and_expands_on_hover() {
        let content_w = 500u32;
        for dpi in [1.0f32, 1.25, 1.5, 2.0] {
            let gutter = rail_gutter_px(dpi);
            let idle = compute_scrollbar_geometry(content_w, 800, 3200, 400, 2400, dpi, false).unwrap();
            let active = compute_scrollbar_geometry(content_w, 800, 3200, 400, 2400, dpi, true).unwrap();

            assert!(
                idle.track_x >= content_w as i32 + 2,
                "dpi={dpi} idle track_x={} 必须位于内容右外侧",
                idle.track_x
            );
            assert!(
                active.track_x >= content_w as i32 + 2,
                "dpi={dpi} active track_x={} 必须位于内容右外侧",
                active.track_x
            );
            assert!(
                active.track_x + active.bar_w < (content_w + gutter) as i32,
                "dpi={dpi} 激活态滑块不得溢出透明外槽"
            );
            assert_eq!(idle.hit_left, content_w as i32);
            assert_eq!(idle.hit_right, (content_w + gutter) as i32);
            assert_eq!(active.hit_left, content_w as i32);
            assert_eq!(active.hit_right, (content_w + gutter) as i32);
            assert!(
                active.bar_w > idle.bar_w,
                "dpi={dpi} 悬停态应从细条展开：idle={} active={}",
                idle.bar_w,
                active.bar_w
            );
        }

        // 1.0x DPI 下精确为 3px -> 5px，并保持像素零污染
        let idle = compute_scrollbar_geometry(content_w, 400, 2000, 200, 1600, 1.0, false).unwrap();
        let active = compute_scrollbar_geometry(content_w, 400, 2000, 200, 1600, 1.0, true).unwrap();
        assert_eq!(idle.bar_w, 3);
        assert_eq!(active.bar_w, 5);
        assert_eq!(active.track_x, content_w as i32 + 3);

        let mut base = Pixmap::new(content_w, 400).unwrap();
        base.fill(tiny_skia::Color::from_rgba8(240, 236, 228, 255));
        let expected_content = base.data().to_vec();
        let mut expanded = extend_pixmap_right_transparent(&base, content_w + rail_gutter_px(1.0)).unwrap();

        // 默认外槽必须 100% alpha=0
        for y in 0..400usize {
            for x in content_w as usize..expanded.width() as usize {
                let a = expanded.data()[(y * expanded.width() as usize + x) * 4 + 3];
                assert_eq!(a, 0, "外槽默认必须 100% 透明");
            }
        }

        // 叠画悬停态滚动条后，[0..content_w] 全部像素逐字节零变动
        draw_scrollbar_overlay(&mut expanded, active, 1.0, true, false, &LIGHT);
        let ew = expanded.width() as usize;
        for y in 0..400usize {
            let row = &expanded.data()[y * ew * 4..y * ew * 4 + content_w as usize * 4];
            let exp = &expected_content[y * content_w as usize * 4..(y + 1) * content_w as usize * 4];
            assert_eq!(row, exp, "第 {y} 行截图内容被外置滚动条污染");
        }
    }

    #[test]
    fn right_approach_zone_ignores_image_body_and_triggers_near_right_edge_and_gutter() {
        let cw = 480u32;
        let ww = cw + rail_gutter_px(1.0);
        let vh = 700u32;

        // 主图左/中/接近右缘之前均不触发
        assert!(!in_right_approach_zone(0, 300, cw, ww, vh, 1.0));
        assert!(!in_right_approach_zone(240, 300, cw, ww, vh, 1.0));
        assert!(!in_right_approach_zone(455, 300, cw, ww, vh, 1.0));

        // 进入右侧 24px 接近区与外置透明槽均触发
        assert!(in_right_approach_zone(456, 300, cw, ww, vh, 1.0));
        assert!(in_right_approach_zone(479, 300, cw, ww, vh, 1.0));
        assert!(in_right_approach_zone(480, 300, cw, ww, vh, 1.0));
        assert!(in_right_approach_zone(ww as i32 - 1, 300, cw, ww, vh, 1.0));

        // 越界坐标不触发
        assert!(!in_right_approach_zone(ww as i32, 300, cw, ww, vh, 1.0));
        assert!(!in_right_approach_zone(470, -1, cw, ww, vh, 1.0));
        assert!(!in_right_approach_zone(470, vh as i32, cw, ww, vh, 1.0));
    }

    #[test]
    fn scroll_state_preserves_relative_position_on_zoom_and_disables_when_content_fits() {
        let fit = compute_initial_viewport_fit(600, 2400, 1920, 1000);
        let mut st = PinScroll::from_fit(fit);
        assert_eq!(st.viewport_h, 880);
        assert_eq!(st.max_scroll_y, 1520);
        st.scroll_y = 760; // 正好 50%

        // 放大到 3600 高：视口仍为 880，滚动比例仍约为 50%
        let vh = st.sync_content_height(3600);
        assert_eq!(vh, 880);
        assert_eq!(st.max_scroll_y, 2720);
        assert!((st.scroll_y - 1360).abs() <= 1, "缩放应保持阅读进度：{}", st.scroll_y);

        // 缩小到 600 高（小于视口上限 880）：退出滚动态，scroll_y 归零
        let vh_small = st.sync_content_height(600);
        assert_eq!(vh_small, 600);
        assert_eq!(st.max_scroll_y, 0);
        assert_eq!(st.scroll_y, 0);

        // 渐隐步进在关闭动画时直接到位
        assert_eq!(step_fade_alpha(0.0, 1.0, false), 1.0);
        assert_eq!(step_fade_alpha(1.0, 0.0, false), 0.0);
        assert!(step_fade_alpha(0.0, 1.0, true) > 0.0 && step_fade_alpha(0.0, 1.0, true) < 1.0);
    }

    #[test]
    fn extract_viewport_slice_copies_exact_rows_without_mutating_full_image() {
        let mut full = Pixmap::new(100, 400).unwrap();
        for y in 0..400u32 {
            let v = (y % 256) as u8;
            for x in 0..100u32 {
                let o = ((y * 100 + x) * 4) as usize;
                full.data_mut()[o..o + 4].copy_from_slice(&[v, 100, 150, 255]);
            }
        }
        let slice = extract_viewport_slice(&full, 120, 100, 0, false).unwrap();
        assert_eq!((slice.width(), slice.height()), (100, 100));
        // 切片第 0 行对应原图第 120 行，末行对应原图第 219 行
        assert_eq!(slice.data()[0], 120);
        let last = (99 * 100) * 4;
        assert_eq!(slice.data()[last], 219);
        // 完整原图尺寸与内容毫发无损
        assert_eq!((full.width(), full.height()), (100, 400));
    }

    #[test]
    fn resample_viewport_slice_handles_4x_tall_pin_with_exact_colors_and_zero_jitter() {
        // 100x5000 合成长图：顶/中/底三段赋予独特纯色条带，放大至 4.0x (400x20000)，仅分配 400x500 切片
        let mut orig = Pixmap::new(100, 5000).unwrap();
        for y in 0..5000u32 {
            let px = if y < 1000 {
                [220u8, 40, 30, 255] // 顶段暖红
            } else if y < 4000 {
                [30u8, 175, 95, 255] // 中段青绿
            } else {
                [45u8, 105, 225, 255] // 底段深蓝
            };
            for x in 0..100u32 {
                let o = ((y * 100 + x) * 4) as usize;
                orig.data_mut()[o..o + 4].copy_from_slice(&px);
            }
        }

        let top = resample_viewport_slice(&orig, 400, 20_000, 0, 500, false).unwrap();
        let mid = resample_viewport_slice(&orig, 400, 20_000, 9_750, 500, false).unwrap();
        let bot = resample_viewport_slice(&orig, 400, 20_000, 19_500, 500, false).unwrap();
        assert_eq!((top.width(), top.height()), (400, 500));
        assert_eq!((mid.width(), mid.height()), (400, 500));
        assert_eq!((bot.width(), bot.height()), (400, 500));

        let sample = |pm: &Pixmap, x: usize, y: usize| -> [u8; 4] {
            let o = (y * pm.width() as usize + x) * 4;
            [pm.data()[o], pm.data()[o + 1], pm.data()[o + 2], pm.data()[o + 3]]
        };
        assert_eq!(sample(&top, 200, 250), [220, 40, 30, 255]);
        assert_eq!(sample(&mid, 200, 250), [30, 175, 95, 255]);
        assert_eq!(sample(&bot, 200, 250), [45, 105, 225, 255]);

        // 亚像素连续性：在渐变边界处（y=1000 -> 虚拟 y=4000）滚动 1px，重叠行必须逐字节完全一致（零抖动）
        let s0 = resample_viewport_slice(&orig, 400, 20_000, 3_980, 500, false).unwrap();
        let s1 = resample_viewport_slice(&orig, 400, 20_000, 3_981, 500, false).unwrap();
        let row_bytes = 400 * 4;
        assert_eq!(
            &s0.data()[row_bytes..500 * row_bytes],
            &s1.data()[0..499 * row_bytes],
            "单像素滚动重叠行必须零抖动一致"
        );

        // 最近邻快速切片同样逐像素准确且仅分配 400x500
        let rough_mid = resample_viewport_slice(&orig, 400, 20_000, 9_750, 500, true).unwrap();
        assert_eq!((rough_mid.width(), rough_mid.height()), (400, 500));
        assert_eq!(sample(&rough_mid, 200, 250), [30, 175, 95, 255]);

        // 降采样切片与全图 box 降采样切片逐字节一致
        let mut grad = Pixmap::new(80, 200).unwrap();
        for y in 0..200u32 {
            for x in 0..80u32 {
                let o = ((y * 80 + x) * 4) as usize;
                grad.data_mut()[o..o + 4].copy_from_slice(&[((x * 3) % 256) as u8, (y % 256) as u8, 120, 255]);
            }
        }
        let full_down = scale::resample(&grad, 40, 100).unwrap();
        let full_slice = extract_viewport_slice(&full_down, 25, 40, 0, false).unwrap();
        let direct_slice = resample_viewport_slice(&grad, 40, 100, 25, 40, false).unwrap();
        assert_eq!(direct_slice.data(), full_slice.data());
    }

    /// Light / Dark 视觉自检：左右并排对比超长贴图外置独立悬浮滚动条的两种状态：
    /// 左列为滚轮/接近唤出态（3px 极细独立浮条、无轨道），右列为直接悬停态（5px 暖陶土浮条 + 柔和胶囊轨道），
    /// 清晰呈现截图右边框外侧 3px 空气间隙与零像素内容遮挡。
    #[test]
    #[ignore]
    fn tall_pin_scrollbar_visual_dump() {
        use crate::editor::Point;
        use crate::render::text::{self as dwrite, FontSpec};

        let dir = std::env::temp_dir().join("loupe-visual-qa");
        std::fs::create_dir_all(&dir).unwrap();

        for (name, palette) in [("light", &LIGHT), ("dark", &DARK)] {
            // 构造一张 440x2200 模拟长网页内容图（卡片贴近右缘以便直观看清零遮挡）
            let (cw, ch) = (440u32, 2200u32);
            let mut content = Pixmap::new(cw, ch).unwrap();
            let bg = tiny_skia::Color::from_rgba8(palette.bg[0], palette.bg[1], palette.bg[2], 255);
            content.fill(bg);

            let header_spec = FontSpec::ui(15.5);
            let body_spec = FontSpec::ui(13.0);
            let mono_spec = FontSpec::mono(11.5);
            for sec in 0..14u32 {
                let y0 = 20 + sec * 152;
                let card_rect = SelRect {
                    x: 16,
                    y: y0 as i32,
                    w: cw as i32 - 32,
                    h: 132,
                };
                crate::overlay::shape::rounded_rect(
                    &mut content,
                    card_rect,
                    10.0,
                    palette.surface,
                    Some(palette.border),
                );
                dwrite::draw(
                    &mut content,
                    Point::new(30.0, y0 as f32 + 16.0),
                    &format!("Section {:02}  Detached Rail QA", sec + 1),
                    &header_spec,
                    palette.text,
                    Transform::identity(),
                );
                dwrite::draw(
                    &mut content,
                    Point::new(30.0, y0 as f32 + 46.0),
                    "外置独立透明滚槽位于截图右边界之外，零像素遮挡。",
                    &body_spec,
                    palette.text_dim,
                    Transform::identity(),
                );
                dwrite::draw(
                    &mut content,
                    Point::new(30.0, y0 as f32 + 74.0),
                    "Wheel scrolls; Ctrl+Wheel zooms to 400%; Alt opacity.",
                    &body_spec,
                    palette.text_dim,
                    Transform::identity(),
                );
                dwrite::draw(
                    &mut content,
                    Point::new(30.0, y0 as f32 + 102.0),
                    &format!("content_right={cw}  air_gap=3px  edge_clean=100%"),
                    &mono_spec,
                    palette.accent_text,
                    Transform::identity(),
                );
            }

            let framed = border::with_border(&content, true).unwrap();
            let fit = compute_initial_viewport_fit(framed.width(), framed.height(), 1920, 820);
            assert!(fit.is_scrollable());
            let scroll_y = fit.max_scroll_y / 3;
            let gutter = rail_gutter_px(1.0);
            let base_slice =
                extract_viewport_slice(&framed, scroll_y, fit.viewport_h, border::BORDER_PAD as i32, true).unwrap();
            let slice_w = base_slice.width();
            let slice_h = base_slice.height();
            let panel_w = slice_w + gutter;

            // 状态 (a)：滚轮/右侧接近唤出（3px 极细浮条，无轨道）
            let mut idle_panel = extend_pixmap_right_transparent(&base_slice, panel_w).unwrap();
            let idle_geom = compute_scrollbar_geometry(
                slice_w,
                slice_h,
                framed.height(),
                scroll_y,
                fit.max_scroll_y,
                1.0,
                false,
            )
            .unwrap();
            draw_scrollbar_overlay(&mut idle_panel, idle_geom, 1.0, false, false, palette);

            // 状态 (b)：直接悬停/拖拽（5px 暖陶土浮条 + 柔和胶囊轨道 + 截屏隐藏角标）
            let mut hover_panel = extend_pixmap_right_transparent(&base_slice, panel_w).unwrap();
            let hover_geom =
                compute_scrollbar_geometry(slice_w, slice_h, framed.height(), scroll_y, fit.max_scroll_y, 1.0, true)
                    .unwrap();
            draw_scrollbar_overlay(&mut hover_panel, hover_geom, 1.0, true, false, palette);
            super::super::tools::draw_capture_exclude_badge_with_palette(
                &mut hover_panel,
                border::BORDER_PAD as i32,
                (slice_w, slice_h),
                1.0,
                palette,
            );

            // 在中性对比桌面底布上并排合成，直观看清外置 3px 透明空气间隙与双态差异
            let pad_outer = 28u32;
            let header_h = 44u32;
            let gap_mid = 36u32;
            let canvas_w = pad_outer * 2 + panel_w * 2 + gap_mid;
            let canvas_h = pad_outer * 2 + header_h + slice_h;
            let mut board = Pixmap::new(canvas_w, canvas_h).unwrap();
            let backdrop = if name == "light" {
                tiny_skia::Color::from_rgba8(232, 229, 222, 255)
            } else {
                tiny_skia::Color::from_rgba8(18, 18, 17, 255)
            };
            board.fill(backdrop);

            let label_spec = FontSpec::ui(14.0);
            dwrite::draw(
                &mut board,
                Point::new(pad_outer as f32 + 4.0, pad_outer as f32 + 8.0),
                "(a) Wheel / Approach: 3px detached floating rail (no track)",
                &label_spec,
                palette.text,
                Transform::identity(),
            );
            dwrite::draw(
                &mut board,
                Point::new((pad_outer + panel_w + gap_mid) as f32 + 4.0, pad_outer as f32 + 8.0),
                "(b) Direct Hover: 5px terracotta rail + subtle pill track",
                &label_spec,
                palette.accent_text,
                Transform::identity(),
            );

            let y_top = (pad_outer + header_h) as i32;
            board.draw_pixmap(
                pad_outer as i32,
                y_top,
                idle_panel.as_ref(),
                &tiny_skia::PixmapPaint::default(),
                Transform::identity(),
                None,
            );
            board.draw_pixmap(
                (pad_outer + panel_w + gap_mid) as i32,
                y_top,
                hover_panel.as_ref(),
                &tiny_skia::PixmapPaint::default(),
                Transform::identity(),
                None,
            );

            let straight = scale::unpremultiply_pixmap(&board).unwrap();
            straight.save_png(dir.join(format!("tall_pin_{name}.png"))).unwrap();
        }
    }
}
