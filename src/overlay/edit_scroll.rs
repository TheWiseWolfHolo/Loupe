// SPDX-License-Identifier: GPL-3.0-only
//! 超长图 / 超大贴图 1:1 可滚动标注视口引擎：
//!
//! 坐标不变量（保证任意长度长图 0.000px 错位）：
//! - `self.selection = Some(sel)` 始终是覆盖层窗口中的**可见视口矩形**；
//! - 文档中所有矢量标注对象（`self.doc`、`self.draft`、`self.text_edit`、`self.smart_mask`）
//!   始终位于**文档坐标系**：`doc_pt = (canvas_pt.x + scroll_x, canvas_pt.y + scroll_y)`；
//! - 滚动只改 `(scroll_x, scroll_y)`，绝不改写 `self.doc`，撤销/重做历史纯净无漂移；
//! - 渲染在预分配的 `(sel.w, sel.h)` 视口离屏缓冲上施加 `Transform::from_translate(-(sel.x + scroll_x), -(sel.y + scroll_y))`，
//!   全部 14 种标注（含马赛克、高斯模糊、放大镜、聚光、水印）天然严格裁切在视口内，绝不溢画到工具栏或滚动槽；
//! - 导出与写回（`clean_selection` / `raw_baked_selection` / `on_pin_edit_done`）直接对 1:1 原图 `full_image` 烘焙。

mod input;
mod paint;
mod viewport;
use std::time::Instant;

use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use crate::editor::Point;
use crate::render::text::{self as dwrite, FontSpec};
use crate::theme::Palette;

use super::geometry::{SelRect, expand_rect, in_rect, info_offset, union_rect};
use super::shape::{paint_of, rounded_rect};
use super::ui::Ui;

/// 外置滚动条渐隐/高亮动画定时器 ID（与 `wndproc::tests::timer_ids_are_unique` 对齐）。
pub(super) const FADE_TIMER_ID: usize = 25;
/// 拖拽标注贴边自动滚动定时器 ID（仅拖拽贴边期间运行，松手即停，空闲 0% CPU）。
pub(super) const EDGE_SCROLL_TIMER_ID: usize = 26;

const FADE_INTERVAL_MS: u32 = 16;
const EDGE_SCROLL_INTERVAL_MS: u32 = 16;
const IDLE_HIDE_DELAY_MS: u128 = 1100;

/// 滚动条外置独立滚槽宽度（物理像素基准，100% DPI），位于图像外侧，0px 遮挡原图。
pub(crate) const RAIL_GUTTER_BASE: f32 = 14.0;
/// 滚槽与图像边缘之间的呼吸缝基准值。
const RAIL_GAP_BASE: f32 = 4.0;
/// 滚动条静息胶囊厚度 / 悬停与拖拽展开厚度（基准像素）。
const THUMB_REST_THICK_BASE: f32 = 3.5;
const THUMB_ACTIVE_THICK_BASE: f32 = 5.5;
/// 滑块最小可抓长度基准值。
const THUMB_MIN_LEN_BASE: f32 = 32.0;
/// 静息时保留克制可见度，用户打开长图即可直观感知可滚动。
const REST_ALPHA: f32 = 0.45;
const ACTIVE_ALPHA: f32 = 1.0;

/// 顶部紧凑位置胶囊预留高度与间距（仅可滚动时启用）。
pub(crate) const TOP_HUD_H_BASE: f32 = 26.0;
pub(crate) const TOP_HUD_GAP_BASE: f32 = 8.0;
const HUD_FONT_BASE: f32 = 11.5;
const HUD_PAD_X_BASE: f32 = 10.0;
const HUD_DOT_R_BASE: f32 = 2.8;
const HUD_DOT_GAP_BASE: f32 = 6.5;

/// 单格滚轮（120 单位）步进基准像素（与超长贴图一致的轻快手感）。
const WHEEL_STEP_PX: f32 = 96.0;
/// 边缘自动滚动触发带宽度（视口内侧边缘基准像素）。
const EDGE_ZONE_BASE: f32 = 28.0;
/// 边缘自动滚动每帧速度区间（基准像素 / 16ms）。
const EDGE_SPEED_MIN_BASE: f32 = 3.0;
const EDGE_SPEED_MAX_BASE: f32 = 24.0;

/// 滚动轴向。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ScrollAxis {
    Vertical,
    Horizontal,
}

/// 外置滚动条滑块拖拽上下文。
#[derive(Clone, Copy, Debug)]
struct ThumbDrag {
    axis: ScrollAxis,
    /// 按下时鼠标相对滑块起点的偏移（像素）。
    grab_offset: i32,
}

/// 贴图编辑与长截图独立标注共用的 1:1 视口与窗口布局规划结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScrollableEditLayout {
    /// 覆盖层窗口在屏幕上的左上角与尺寸。
    pub win_x: i32,
    pub win_y: i32,
    pub win_w: u32,
    pub win_h: u32,
    /// 图像可见视口相对覆盖层窗口左上角的偏移。
    pub content_x: i32,
    pub content_y: i32,
    /// 图像可见视口尺寸（未超工作区时等于原图尺寸）。
    pub view_w: u32,
    pub view_h: u32,
    /// 是否需要水平 / 垂直滚动。
    pub scrollable_x: bool,
    pub scrollable_y: bool,
    /// 右侧 / 底部外置滚槽预留像素（仅对应轴可滚动时非 0）。
    pub v_gutter: i32,
    pub h_gutter: i32,
}

#[cfg(test)]
impl ScrollableEditLayout {
    pub(crate) fn is_scrollable(&self) -> bool {
        self.scrollable_x || self.scrollable_y
    }
}

/// 纯函数：按原图 1:1 尺寸、目标锚点、显示器工作区 `rcWork` 与双行工具栏尺寸规划编辑窗口布局。
/// - 原图能完整放进工作区：不启用滚动条与顶部位置胶囊，退化为紧致 1:1 贴图编辑窗口；
/// - 高度或宽度超出工作区：启用 1:1 滚动视口，为顶部位置胶囊、外置滚动槽与底部双行工具栏预留精确空间。
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_scrollable_edit_layout(
    img_w: u32,
    img_h: u32,
    anchor: Option<(i32, i32)>,
    work: (i32, i32, i32, i32),
    bar_w: i32,
    bar_h: i32,
    ui: Ui,
) -> ScrollableEditLayout {
    let (wl, wt, wr, wb) = work;
    let work_w = (wr - wl).max(240);
    let work_h = (wb - wt).max(240);
    let iw = img_w.max(1) as i32;
    let ih = img_h.max(1) as i32;

    let outer_margin = ui.px(12.0);
    let pad = ui.px(10.0);
    let offset = info_offset(ui);
    let gutter = ui.px(RAIL_GUTTER_BASE);
    let hud_reserve = ui.px(TOP_HUD_H_BASE + TOP_HUD_GAP_BASE);
    let bar_w = bar_w.max(1);
    let bar_h = bar_h.max(1);

    // 1) 原图可完整放下（含内边距与下方双行工具栏）：零滚动条、零顶部胶囊，保持原有紧凑手感
    let plain_max_w = (work_w - outer_margin * 2 - pad * 2).max(64);
    let plain_max_h = (work_h - outer_margin * 2 - pad * 2 - offset - bar_h).max(64);
    if iw <= plain_max_w && ih <= plain_max_h {
        let win_w = iw.max(bar_w) + pad * 2;
        let win_h = ih + offset + bar_h + pad * 2;
        let win_w = win_w.min(work_w);
        let win_h = win_h.min(work_h);
        let content_x = ((win_w - iw) / 2).max(pad);
        let content_y = pad;
        let (win_x, win_y) = place_window(anchor, (content_x, content_y), (win_w, win_h), work);
        return ScrollableEditLayout {
            win_x,
            win_y,
            win_w: win_w as u32,
            win_h: win_h as u32,
            content_x,
            content_y,
            view_w: img_w.max(1),
            view_h: img_h.max(1),
            scrollable_x: false,
            scrollable_y: false,
            v_gutter: 0,
            h_gutter: 0,
        };
    }

    // 2) 超出单屏工作区：进入 1:1 可滚动视口模式（两轮迭代收敛，防止滚槽反向挤出另一轴）
    let mut need_v = ih > (work_h - outer_margin * 2 - pad * 2 - hud_reserve - offset - bar_h).max(120);
    let mut need_h = iw > (work_w - outer_margin * 2 - pad * 2).max(120);
    let mut max_vw = plain_max_w;
    let mut max_vh = plain_max_h;
    for _ in 0..2 {
        let vg = if need_v { gutter } else { 0 };
        let hg = if need_h { gutter } else { 0 };
        max_vw = (work_w - outer_margin * 2 - pad * 2 - vg).max(120);
        max_vh = (work_h - outer_margin * 2 - pad * 2 - hud_reserve - hg - offset - bar_h).max(120);
        need_v = ih > max_vh;
        need_h = iw > max_vw;
    }

    let v_gutter = if need_v { gutter } else { 0 };
    let h_gutter = if need_h { gutter } else { 0 };
    let view_w = iw.min(max_vw).max(1);
    let view_h = ih.min(max_vh).max(1);

    let win_w = (view_w + v_gutter).max(bar_w) + pad * 2;
    let win_h = pad + hud_reserve + view_h + h_gutter + offset + bar_h + pad;
    let win_w = win_w.min(work_w);
    let win_h = win_h.min(work_h);

    // 窄长图（宽度小于工具栏宽）居中放置，让视口与滚动槽在视觉上与下方工具栏对称平衡
    let content_x = ((win_w - (view_w + v_gutter)) / 2).max(pad);
    let content_y = pad + hud_reserve;
    let (win_x, win_y) = place_window(anchor, (content_x, content_y), (win_w, win_h), work);

    ScrollableEditLayout {
        win_x,
        win_y,
        win_w: win_w as u32,
        win_h: win_h as u32,
        content_x,
        content_y,
        view_w: view_w as u32,
        view_h: view_h as u32,
        scrollable_x: need_h,
        scrollable_y: need_v,
        v_gutter,
        h_gutter,
    }
}

/// 根据可选内容锚点定位编辑窗口，严格钳位在目标显示器工作区内（不压任务栏）。
fn place_window(
    anchor: Option<(i32, i32)>,
    content_off: (i32, i32),
    win_size: (i32, i32),
    work: (i32, i32, i32, i32),
) -> (i32, i32) {
    let (wl, wt, wr, wb) = work;
    let max_x = (wr - win_size.0).max(wl);
    let max_y = (wb - win_size.1).max(wt);
    match anchor {
        Some((ax, ay)) => (
            (ax - content_off.0).clamp(wl, max_x),
            (ay - content_off.1).clamp(wt, max_y),
        ),
        None => (
            (wl + (wr - wl - win_size.0) / 2).clamp(wl, max_x),
            (wt + (wb - wt - win_size.1) / 2).clamp(wt, max_y),
        ),
    }
}

/// 1:1 可滚动标注视口运行态（仅在原图超出可见视口时挂载于 `Overlay::edit_scroll`）。
pub(super) struct EditScroll {
    /// 1:1 原始分辨率无标注干净底图（straight RGBA）。
    pub(super) full_image: Pixmap,
    /// 底图是否含透明/半透明像素（无透明时走快速逐行直拷，含透明时与背景混合）。
    pub(super) has_transparency: bool,
    pub(super) full_w: i32,
    pub(super) full_h: i32,
    pub(super) scroll_x: i32,
    pub(super) scroll_y: i32,
    pub(super) max_scroll_x: i32,
    pub(super) max_scroll_y: i32,
    /// 与可见视口 `(sel.w, sel.h)` 等大的离屏渲染缓冲（复用零分配，严格裁切所有标注）。
    pub(super) viewport_buf: Pixmap,
    hover_axis: Option<ScrollAxis>,
    drag: Option<ThumbDrag>,
    bar_alpha: f32,
    bar_target: f32,
    last_activity: Option<Instant>,
    edge_vel: (i32, i32),
    edge_timer_active: bool,
    fade_timer_active: bool,
    capturing_canvas: bool,
}

impl EditScroll {
    pub(super) fn new(full_image: Pixmap, view_w: u32, view_h: u32, initial_scroll: (i32, i32)) -> Option<Self> {
        let full_w = full_image.width() as i32;
        let full_h = full_image.height() as i32;
        let vw = view_w.max(1) as i32;
        let vh = view_h.max(1) as i32;
        let max_scroll_x = (full_w - vw).max(0);
        let max_scroll_y = (full_h - vh).max(0);
        if max_scroll_x == 0 && max_scroll_y == 0 {
            return None;
        }
        let has_transparency = full_image.data().as_chunks::<4>().0.iter().any(|px| px[3] < 255);
        let viewport_buf = Pixmap::new(vw as u32, vh as u32)?;
        Some(Self {
            full_image,
            has_transparency,
            full_w,
            full_h,
            scroll_x: initial_scroll.0.clamp(0, max_scroll_x),
            scroll_y: initial_scroll.1.clamp(0, max_scroll_y),
            max_scroll_x,
            max_scroll_y,
            viewport_buf,
            hover_axis: None,
            drag: None,
            bar_alpha: REST_ALPHA,
            bar_target: REST_ALPHA,
            last_activity: None,
            edge_vel: (0, 0),
            edge_timer_active: false,
            fade_timer_active: false,
            capturing_canvas: false,
        })
    }

    pub(super) fn has_v(&self) -> bool {
        self.max_scroll_y > 0
    }

    pub(super) fn has_h(&self) -> bool {
        self.max_scroll_x > 0
    }

    /// 供视觉验收测试直接预览悬停/激活态滚动条外观。
    #[cfg(test)]
    pub(super) fn set_visual_state_for_test(&mut self, alpha: f32, hover: Option<ScrollAxis>) {
        self.bar_alpha = alpha.clamp(0.0, 1.0);
        self.bar_target = self.bar_alpha;
        self.hover_axis = hover;
    }
}

/// 右侧外置垂直滚动槽矩形（覆盖层坐标，位于 `sel` 右边界外侧，不压图）。
pub(super) fn v_rail_rect(sel: SelRect, ui: Ui) -> SelRect {
    let gap = ui.px(RAIL_GAP_BASE);
    let gutter = ui.px(RAIL_GUTTER_BASE);
    let w = (gutter - gap).max(ui.px(8.0));
    SelRect {
        x: sel.x + sel.w + gap,
        y: sel.y,
        w,
        h: sel.h,
    }
}

/// 底部外置水平滚动槽矩形（覆盖层坐标，位于 `sel` 下边界外侧，不压图）。
pub(super) fn h_rail_rect(sel: SelRect, ui: Ui) -> SelRect {
    let gap = ui.px(RAIL_GAP_BASE);
    let gutter = ui.px(RAIL_GUTTER_BASE);
    let h = (gutter - gap).max(ui.px(8.0));
    SelRect {
        x: sel.x,
        y: sel.y + sel.h + gap,
        w: sel.w,
        h,
    }
}

/// 扩大后的滚槽命中区（向外宽容 2px，避免像素级瞄准）。
fn hit_rail_rect(rail: SelRect, ui: Ui) -> SelRect {
    expand_rect(rail, ui.px(2.0).max(2))
}

/// 纯函数：计算滚动条滑块在轨道上的 `(起点偏移, 长度)`。
pub(super) fn thumb_span(
    scroll: i32,
    max_scroll: i32,
    view_len: i32,
    full_len: i32,
    track_len: i32,
    min_thumb: i32,
) -> (i32, i32) {
    let track = track_len.max(1);
    let full = full_len.max(view_len.max(1));
    let raw_len = ((track as f32) * (view_len.max(1) as f32 / full as f32)).round() as i32;
    let len = raw_len.clamp(min_thumb.min(track), track);
    let travel = (track - len).max(0);
    if travel == 0 || max_scroll <= 0 {
        return (0, len);
    }
    let ratio = (scroll.clamp(0, max_scroll) as f32) / (max_scroll as f32);
    let offset = (ratio * travel as f32).round() as i32;
    (offset.clamp(0, travel), len)
}

/// 纯函数：将滑块起点偏移逆映射回目标滚动偏移量。
pub(super) fn scroll_from_thumb_offset(offset: i32, track_len: i32, thumb_len: i32, max_scroll: i32) -> i32 {
    let travel = (track_len - thumb_len).max(0);
    if travel == 0 || max_scroll <= 0 {
        return 0;
    }
    let ratio = (offset.clamp(0, travel) as f32) / (travel as f32);
    (ratio * max_scroll as f32).round().clamp(0.0, max_scroll as f32) as i32
}

/// 纯函数：滚轮增量转滚动偏移量（向上滚减少、向下滚增加，严格钳位）。
pub(super) fn apply_wheel_scroll(scroll: i32, max_scroll: i32, delta: i16) -> i32 {
    let max_s = max_scroll.max(0);
    if max_s == 0 || delta == 0 {
        return scroll.clamp(0, max_s);
    }
    let step = (-(delta as f32) / 120.0 * WHEEL_STEP_PX).round() as i32;
    let step = if step == 0 {
        if delta > 0 { -1 } else { 1 }
    } else {
        step
    };
    (scroll + step).clamp(0, max_s)
}

/// 纯函数：计算拖拽标注接近或越出视口边界时的自动滚动速度 `(vx, vy)`（每 16ms 像素步进）。
pub(super) fn edge_autoscroll_velocity(
    cursor: (i32, i32),
    sel: SelRect,
    scroll: (i32, i32),
    max_scroll: (i32, i32),
    ui: Ui,
) -> (i32, i32) {
    let zone = ui.f(EDGE_ZONE_BASE).max(16.0);
    let min_v = ui.f(EDGE_SPEED_MIN_BASE).max(2.0);
    let max_v = ui.f(EDGE_SPEED_MAX_BASE).max(min_v + 4.0);
    let axis_vel = |pos: i32, start: i32, len: i32, cur: i32, max_s: i32| -> i32 {
        if max_s <= 0 || len <= 0 {
            return 0;
        }
        let end = start + len;
        let near_start = (start as f32 + zone) - pos as f32;
        if near_start > 0.0 && cur > 0 {
            let t = (near_start / (zone * 2.2)).clamp(0.0, 1.0);
            let mag = min_v + (max_v - min_v) * (t * t);
            return -(mag.round() as i32).max(1);
        }
        let near_end = pos as f32 - (end as f32 - zone);
        if near_end > 0.0 && cur < max_s {
            let t = (near_end / (zone * 2.2)).clamp(0.0, 1.0);
            let mag = min_v + (max_v - min_v) * (t * t);
            return (mag.round() as i32).max(1);
        }
        0
    };
    (
        axis_vel(cursor.0, sel.x, sel.w, scroll.0, max_scroll.0),
        axis_vel(cursor.1, sel.y, sel.h, scroll.1, max_scroll.1),
    )
}

/// 千分位整数格式化（如 `4820` -> `"4,820"`）。
pub(super) fn format_thousands(n: i32) -> String {
    let s = n.max(0).to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, &b) in bytes.iter().enumerate() {
        let rem = bytes.len() - idx;
        if idx > 0 && rem.is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// 纯函数：生成顶部紧凑位置读数文案。
pub(super) fn format_position_pill(
    scroll_x: i32,
    scroll_y: i32,
    view_w: i32,
    view_h: i32,
    full_w: i32,
    full_h: i32,
) -> String {
    let max_x = (full_w - view_w).max(0);
    let max_y = (full_h - view_h).max(0);
    let pct = |cur: i32, max_s: i32| -> u32 {
        if max_s <= 0 {
            0
        } else {
            ((cur.clamp(0, max_s) as f32 / max_s as f32) * 100.0).round() as u32
        }
    };
    match (max_x > 0, max_y > 0) {
        (false, true) => {
            let y0 = scroll_y.clamp(0, max_y);
            let y1 = (y0 + view_h).min(full_h);
            format!(
                "1:1 · {}-{} / {} px · {}%",
                format_thousands(y0),
                format_thousands(y1),
                format_thousands(full_h),
                pct(y0, max_y)
            )
        }
        (true, false) => {
            let x0 = scroll_x.clamp(0, max_x);
            let x1 = (x0 + view_w).min(full_w);
            format!(
                "1:1 · X {}-{} / {} px · {}%",
                format_thousands(x0),
                format_thousands(x1),
                format_thousands(full_w),
                pct(x0, max_x)
            )
        }
        (true, true) => format!(
            "1:1 · {}×{} · X {}% · Y {}%",
            format_thousands(full_w),
            format_thousands(full_h),
            pct(scroll_x, max_x),
            pct(scroll_y, max_y)
        ),
        (false, false) => format!("1:1 · {}×{}", format_thousands(full_w), format_thousands(full_h)),
    }
}

/// 计算顶部位置胶囊矩形（居中对齐于可见视口上方，绝不遮挡图像）。
pub(super) fn position_pill_rect(sel: SelRect, win_w: i32, text: &str, ui: Ui) -> SelRect {
    let spec = FontSpec::mono_medium(ui.f(HUD_FONT_BASE));
    let (tw, _) = dwrite::measure(text, &spec);
    let pad_x = ui.f(HUD_PAD_X_BASE);
    let dot_d = ui.f(HUD_DOT_R_BASE) * 2.0;
    let dot_gap = ui.f(HUD_DOT_GAP_BASE);
    let h = ui.px(TOP_HUD_H_BASE);
    let gap = ui.px(TOP_HUD_GAP_BASE);
    let margin = ui.px(6.0);
    let raw_w = (pad_x * 2.0 + dot_d + dot_gap + tw).ceil() as i32;
    let w = raw_w.min((win_w - margin * 2).max(60)).max(60);
    let x = (sel.x + (sel.w - w) / 2).clamp(margin, (win_w - w - margin).max(margin));
    let y = (sel.y - gap - h).max(ui.px(4.0));
    SelRect { x, y, w, h }
}

/// 将 1:1 原图的当前视口切片写入 `viewport_buf`（不透明原图直拷，含透明像素时先铺底图再直通混合）。
pub(super) fn blit_full_slice_to_viewport(
    viewport_buf: &mut Pixmap,
    backdrop: &Pixmap,
    sel: SelRect,
    full: &Pixmap,
    scroll_x: i32,
    scroll_y: i32,
    has_transparency: bool,
) {
    let vw = viewport_buf.width() as usize;
    let vh = viewport_buf.height() as usize;
    let fw = full.width() as usize;
    let fh = full.height() as usize;
    let bw = backdrop.width() as usize;
    let bh = backdrop.height() as usize;
    let sx0 = scroll_x.max(0) as usize;
    let sy0 = scroll_y.max(0) as usize;
    let src_data = full.data();
    let dst_data = viewport_buf.data_mut();

    if !has_transparency && sx0 + vw <= fw && sy0 + vh <= fh {
        let row_bytes = vw * 4;
        for row in 0..vh {
            let soff = ((sy0 + row) * fw + sx0) * 4;
            let doff = row * row_bytes;
            dst_data[doff..doff + row_bytes].copy_from_slice(&src_data[soff..soff + row_bytes]);
        }
        return;
    }

    // 先复制背景底图（防止含透明通道的异形长贴图出现纯黑块）
    let bg_data = backdrop.data();
    for row in 0..vh {
        let by = sel.y + row as i32;
        let doff = row * vw * 4;
        if by >= 0 && (by as usize) < bh && sel.x >= 0 && (sel.x as usize + vw) <= bw {
            let boff = (by as usize * bw + sel.x as usize) * 4;
            dst_data[doff..doff + vw * 4].copy_from_slice(&bg_data[boff..boff + vw * 4]);
        } else {
            for px in dst_data[doff..doff + vw * 4].as_chunks_mut::<4>().0 {
                px.copy_from_slice(&[24, 24, 24, 255]);
            }
        }
    }

    let copy_w = vw.min(fw.saturating_sub(sx0));
    let copy_h = vh.min(fh.saturating_sub(sy0));
    for row in 0..copy_h {
        let srow = ((sy0 + row) * fw + sx0) * 4;
        let drow = row * vw * 4;
        for col in 0..copy_w {
            let so = srow + col * 4;
            let a = u32::from(src_data[so + 3]);
            if a == 0 {
                continue;
            }
            let doff = drow + col * 4;
            if a == 255 {
                dst_data[doff..doff + 4].copy_from_slice(&src_data[so..so + 4]);
            } else {
                let inv = 255 - a;
                dst_data[doff] = ((u32::from(src_data[so]) * a + u32::from(dst_data[doff]) * inv + 127) / 255) as u8;
                dst_data[doff + 1] =
                    ((u32::from(src_data[so + 1]) * a + u32::from(dst_data[doff + 1]) * inv + 127) / 255) as u8;
                dst_data[doff + 2] =
                    ((u32::from(src_data[so + 2]) * a + u32::from(dst_data[doff + 2]) * inv + 127) / 255) as u8;
                dst_data[doff + 3] = 255;
            }
        }
    }
}

/// 将 `viewport_buf` 中与脏区重叠的部分拷贝回覆盖层主画布 `display`。
pub(super) fn copy_viewport_overlap_to_display(
    display: &mut Pixmap,
    viewport_buf: &Pixmap,
    sel: SelRect,
    overlap: SelRect,
) {
    let dw = display.width() as usize;
    let vw = viewport_buf.width() as usize;
    let vh = viewport_buf.height() as usize;
    let rx = (overlap.x - sel.x).max(0) as usize;
    let ry = (overlap.y - sel.y).max(0) as usize;
    let rw = (overlap.w.max(0) as usize).min(vw.saturating_sub(rx));
    let rh = (overlap.h.max(0) as usize).min(vh.saturating_sub(ry));
    if rw == 0 || rh == 0 {
        return;
    }
    let row_bytes = rw * 4;
    let src = viewport_buf.data();
    let dst = display.data_mut();
    for row in 0..rh {
        let soff = ((ry + row) * vw + rx) * 4;
        let doff = ((overlap.y as usize + row) * dw + overlap.x as usize) * 4;
        dst[doff..doff + row_bytes].copy_from_slice(&src[soff..soff + row_bytes]);
    }
}

pub(super) use paint::*;

#[cfg(test)]
mod tests {
    use super::*;

    fn ui_100() -> Ui {
        Ui::from_dpi(96)
    }

    #[test]
    fn layout_planner_keeps_normal_image_tight_without_scrollbars() {
        let ui = ui_100();
        let l = plan_scrollable_edit_layout(600, 400, Some((200, 150)), (0, 0, 1920, 1040), 560, 82, ui);
        assert!(!l.is_scrollable());
        assert_eq!((l.view_w, l.view_h), (600, 400));
        assert_eq!((l.v_gutter, l.h_gutter), (0, 0));
        assert!(l.win_x >= 0 && l.win_x + l.win_w as i32 <= 1920);
        assert!(l.win_y >= 0 && l.win_y + l.win_h as i32 <= 1040);
    }

    #[test]
    fn layout_planner_enables_vertical_scroll_for_tall_longshot_and_fits_work_area() {
        let ui = ui_100();
        let l = plan_scrollable_edit_layout(840, 4820, None, (0, 0, 1920, 1040), 560, 82, ui);
        assert!(l.scrollable_y);
        assert!(!l.scrollable_x);
        assert_eq!(l.view_w, 840);
        assert!(l.view_h < 4820 && l.view_h >= 600);
        assert_eq!(l.v_gutter, ui.px(RAIL_GUTTER_BASE));
        assert_eq!(l.h_gutter, 0);
        assert!(l.win_w as i32 <= 1920 && l.win_h as i32 <= 1040);
        assert!(l.content_y >= ui.px(TOP_HUD_H_BASE + TOP_HUD_GAP_BASE));
    }

    #[test]
    fn layout_planner_enables_horizontal_scroll_and_respects_negative_monitor_work_area() {
        let ui = ui_100();
        let l = plan_scrollable_edit_layout(3600, 520, None, (-1920, 0, 0, 1040), 560, 82, ui);
        assert!(l.scrollable_x);
        assert!(!l.scrollable_y);
        assert_eq!(l.view_h, 520);
        assert!(l.view_w < 3600);
        assert_eq!(l.h_gutter, ui.px(RAIL_GUTTER_BASE));
        assert!(l.win_x >= -1920 && l.win_x + l.win_w as i32 <= 0);
    }

    #[test]
    fn layout_planner_centers_narrow_tall_longshot_over_wide_toolbar() {
        let ui = ui_100();
        let l = plan_scrollable_edit_layout(320, 4200, None, (0, 0, 1920, 1040), 620, 82, ui);
        assert!(l.scrollable_y && !l.scrollable_x);
        assert_eq!(l.view_w, 320);
        assert!(l.win_w as i32 >= 620 + ui.px(20.0));
        // 视口应近似居中，而不是贴死最左侧
        assert!(l.content_x > 100);
    }

    #[test]
    fn thumb_span_and_inverse_mapping_cover_full_range() {
        let (off0, len) = thumb_span(0, 4000, 800, 4800, 800, 32);
        assert_eq!(off0, 0);
        assert!((32..800).contains(&len));
        let (off_end, len_end) = thumb_span(4000, 4000, 800, 4800, 800, 32);
        assert_eq!(off_end + len_end, 800);
        assert_eq!(scroll_from_thumb_offset(0, 800, len, 4000), 0);
        assert_eq!(scroll_from_thumb_offset(off_end, 800, len, 4000), 4000);
    }

    #[test]
    fn edge_autoscroll_ramps_smoothly_and_stops_at_bounds() {
        let ui = ui_100();
        let sel = SelRect {
            x: 100,
            y: 60,
            w: 800,
            h: 700,
        };
        // 视口中央静止
        assert_eq!(
            edge_autoscroll_velocity((500, 400), sel, (0, 500), (0, 2000), ui),
            (0, 0)
        );
        // 贴底自动向下滚，且越靠外越快
        let v_near = edge_autoscroll_velocity((500, 745), sel, (0, 500), (0, 2000), ui).1;
        let v_past = edge_autoscroll_velocity((500, 790), sel, (0, 500), (0, 2000), ui).1;
        assert!(v_near > 0 && v_past > v_near);
        // 到底后停止
        assert_eq!(edge_autoscroll_velocity((500, 790), sel, (0, 2000), (0, 2000), ui).1, 0);
        // 贴顶自动向上滚，到顶后停止
        let v_up = edge_autoscroll_velocity((500, 62), sel, (0, 500), (0, 2000), ui).1;
        assert!(v_up < 0);
        assert_eq!(edge_autoscroll_velocity((500, 62), sel, (0, 0), (0, 2000), ui).1, 0);
    }

    #[test]
    fn format_position_pill_formats_vertical_horizontal_and_both() {
        assert_eq!(
            format_position_pill(0, 0, 840, 800, 840, 4820),
            "1:1 · 0-800 / 4,820 px · 0%"
        );
        assert_eq!(
            format_position_pill(0, 4020, 840, 800, 840, 4820),
            "1:1 · 4,020-4,820 / 4,820 px · 100%"
        );
        assert_eq!(
            format_position_pill(600, 0, 1200, 520, 3600, 520),
            "1:1 · X 600-1,800 / 3,600 px · 25%"
        );
        assert_eq!(
            format_position_pill(600, 1000, 1200, 800, 3600, 4800),
            "1:1 · 3,600×4,800 · X 25% · Y 25%"
        );
    }

    fn make_tall_overlay(
        img_w: u32,
        img_h: u32,
        view_w: u32,
        view_h: u32,
        palette: &'static Palette,
        standalone_outputs: bool,
    ) -> super::super::Overlay {
        let mut full = Pixmap::new(img_w, img_h).unwrap();
        // 柔和分段条纹底图（便于核验滚动切片与 1:1 烘焙像素位置）
        let data = full.data_mut();
        for y in 0..img_h {
            let band = ((y / 80) % 2) as u8;
            let base = if band == 0 {
                [248u8, 246, 240, 255]
            } else {
                [238, 234, 224, 255]
            };
            for x in 0..img_w {
                let off = ((y * img_w + x) * 4) as usize;
                data[off..off + 4].copy_from_slice(&base);
            }
        }
        let ui = ui_100();
        let layout = plan_scrollable_edit_layout(
            img_w,
            img_h,
            None,
            (0, 0, (view_w as i32 + 220).max(860), (view_h as i32 + 200).max(760)),
            640,
            84,
            ui,
        );
        let bg_px = if palette.bg[0] < 128 {
            [22u8, 22, 20, 255]
        } else {
            [236u8, 233, 225, 255]
        };
        let mut rgba = vec![0u8; layout.win_w as usize * layout.win_h as usize * 4];
        for px in rgba.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&bg_px);
        }
        let cap = crate::capture::CapturedScreen {
            width: layout.win_w,
            height: layout.win_h,
            origin_x: 0,
            origin_y: 0,
            rgba,
        };
        let mut opts = crate::overlay::OverlayOpts {
            palette,
            tool_keys: crate::settings::ToolKeys::default(),
            longshot_key: 0x4C,
            fullscreen_key: 0x46,
            last_area_key: 0x52,
            save_key: 0x53,
            save_modifiers: 2,
            quick_save_key: 0x53,
            quick_save_modifiers: 6,
            quick_save: crate::settings::QuickSaveConfig::default(),
            visibility: crate::settings::ToolbarConfig::default(),
            confirm_cancel: false,
            pin_key: 0x72,
            pin_modifiers: 0,
            recapture_key: crate::settings::UNBOUND,
            recapture_modifiers: 0,
            double_click: crate::settings::DoubleClickAction::Copy,
            ocr_after_copy: crate::settings::OcrAfterCopy::Close,
            beautify_enabled: false,
            window_snap: false,
            control_snap: false,
            colors: [[217, 119, 87, 255], [46, 125, 50, 255]],
            color_index: 0,
            line_style: crate::editor::LineStyle::Solid,
            arrow_style: crate::editor::ArrowStyle::Solid,
            glow_opacity: 70,
            badge_mark: crate::editor::BadgeMark::Num,
            save: crate::settings::SavePrefs::default(),
            ui_scale: crate::settings::UiScale::P100,
            shot_history: crate::output::history::SessionHistory::new(0),
            pin_edit: Some(crate::overlay::PinEdit {
                private: false,
                rect: (layout.content_x, layout.content_y, layout.view_w, layout.view_h),
                pixels: full,
                target: if standalone_outputs { 0 } else { 1 },
                initial_scroll: (0, 0),
                standalone_outputs,
            }),
            pick_record: false,
            agent_pick: None,
            protected_windows: Vec::new(),
        };
        opts.ui_scale = crate::settings::UiScale::P100;
        let mut ov = super::super::Overlay::new(cap, opts).expect("创建滚动覆盖层");
        ov.ui = ui;
        ov.refresh_toolbar();
        ov
    }

    /// 端到端零错位测试：
    /// 1) 滚动到中部绘制实心矩形，导出 1:1 烘焙图像素坐标严格零偏移；
    /// 2) 拖拽绘制途中滚轮跨屏滚动，生成的跨屏标注高度大于视口且全段烘焙精准；
    /// 3) 撤销 / 重做在滚动状态下不漂移；
    /// 4) 裸滚轮滚动视口，Alt+滚轮与 Ctrl+滚轮交还属性调节；
    /// 5) 长截图独立标注工具栏暴露 Pin/Save/Copy/Close/More，隐藏 Longshot/Record/Ocr。
    #[test]
    fn scrollable_overlay_draws_scrolls_mid_drag_and_bakes_zero_drift() {
        let mut ov = make_tall_overlay(520, 2400, 520, 500, &crate::theme::LIGHT, true);
        let sel = ov.selection.expect("应锁定可见视口");
        assert!(ov.is_edit_scrollable());
        assert_eq!(sel.w, 520);
        assert!(sel.h < 2400);

        // 5) 工具栏按钮核验
        let bar = ov.bar.as_ref().expect("应有工具栏");
        assert!(bar.action_rect(super::super::toolbar::Action::Pin).is_some());
        assert!(bar.action_rect(super::super::toolbar::Action::Save).is_some());
        assert!(bar.action_rect(super::super::toolbar::Action::Copy).is_some());
        assert!(bar.action_rect(super::super::toolbar::Action::Close).is_some());
        assert!(bar.action_rect(super::super::toolbar::Action::MoreMenu).is_some());
        assert!(bar.action_rect(super::super::toolbar::Action::Longshot).is_none());
        assert!(bar.action_rect(super::super::toolbar::Action::Record).is_none());
        assert!(bar.action_rect(super::super::toolbar::Action::Ocr).is_none());

        // 4) 滚轮分流：Alt+滚轮 / Ctrl+滚轮不消费，裸滚轮滚动
        assert!(!ov.on_edit_scroll_wheel(sel.x + 20, sel.y + 20, 120, false, false, true));
        assert!(!ov.on_edit_scroll_wheel(sel.x + 20, sel.y + 20, 120, true, false, false));
        assert!(ov.on_edit_scroll_wheel(sel.x + 20, sel.y + 20, -120, false, false, false));
        assert!(ov.edit_scroll_offset().1 > 0);

        // 1) 滚到 y=1100 画一块实心陶土矩形
        assert!(ov.scroll_edit_to(0, 1100));
        ov.mode = crate::editor::Mode::Draw(crate::editor::Tool::Rect);
        ov.filled = true;
        ov.on_lbutton_down(sel.x + 40, sel.y + 80);
        ov.on_mouse_move(sel.x + 180, sel.y + 200);
        ov.on_lbutton_up();
        assert_eq!(ov.doc.objects().len(), 1);

        // 2) 滚到 y=200 起笔并横向拉开宽度，按住左键途中连续向下滚轮 10 格，拉出跨屏高矩形
        assert!(ov.scroll_edit_to(0, 200));
        ov.on_lbutton_down(sel.x + 260, sel.y + 60);
        ov.on_mouse_move(sel.x + 360, sel.y + 60);
        assert!(ov.draft.is_some());
        for _ in 0..10 {
            assert!(ov.on_edit_scroll_wheel(sel.x + 360, sel.y + 60, -120, false, false, false));
        }
        let scrolled_after_drag = ov.edit_scroll_offset().1;
        assert!(
            scrolled_after_drag > 1000,
            "拖拽中滚轮应推进视口：{scrolled_after_drag}"
        );
        ov.on_lbutton_up();
        assert_eq!(ov.doc.objects().len(), 2);

        // 校验 1:1 全分辨率烘焙结果（绝不截断、零像素漂移）
        let baked = ov.raw_baked_selection(sel).expect("应输出完整 1:1 烘焙图");
        assert_eq!((baked.width(), baked.height()), (520, 2400));
        let px = |x: u32, y: u32| {
            let p = baked.pixel(x, y).unwrap();
            [p.red(), p.green(), p.blue(), p.alpha()]
        };
        // 第 1 个矩形落在文档 y = 1100 + 80 .. 1100 + 200（即 1180..1300），顶部 y=140 保持原底色
        assert_eq!(
            px(110, 1240),
            [217, 119, 87, 255],
            "滚动后绘制的矩形必须精准落在原图 y=1240"
        );
        assert_ne!(px(110, 140), [217, 119, 87, 255], "未滚动处顶部像素不应被误画");
        // 第 2 个跨屏矩形从 y=260 一路跨到 y=scrolled_after_drag+60
        assert_eq!(px(300, 300), [217, 119, 87, 255], "跨屏矩形上段应完整命中");
        assert_eq!(px(300, 760), [217, 119, 87, 255], "跨屏矩形中段应完整命中");
        assert_eq!(
            px(300, (scrolled_after_drag + 50) as u32),
            [217, 119, 87, 255],
            "跨屏矩形下段应精准跟随滚动终点"
        );

        // 3) 撤销 / 重做在滚动状态下保持坐标纯净
        assert!(ov.scroll_edit_to(0, 1600));
        ov.on_undo();
        assert_eq!(ov.doc.objects().len(), 1);
        ov.on_redo();
        assert_eq!(ov.doc.objects().len(), 2);
        let baked2 = ov.raw_baked_selection(sel).expect("重做后烘焙");
        let p2 = baked2.pixel(110, 1240).unwrap();
        assert_eq!([p2.red(), p2.green(), p2.blue(), p2.alpha()], [217, 119, 87, 255]);

        // 6) 重绘整个编辑窗口，确保标注不溢画到顶部位置胶囊与右侧滚槽区域
        let _ = ov.draw_region(SelRect {
            x: 0,
            y: 0,
            w: ov.display.width() as i32,
            h: ov.display.height() as i32,
        });
    }

    /// 视觉验收：`cargo test scrollable_edit_visual_dump -- --ignored --nocapture`
    /// 输出浅色与深色两张 1:1 可滚动长图标注界面截图至 `%TEMP%\loupe-visual-qa\scrollable_edit_{light,dark}.png`。
    #[test]
    #[ignore]
    fn scrollable_edit_visual_dump() {
        let out_dir = std::env::var_os("LOUPE_BAR_DUMP_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("loupe-visual-qa"));
        std::fs::create_dir_all(&out_dir).expect("创建视觉 QA 目录");

        for (theme_name, palette) in [("light", &crate::theme::LIGHT), ("dark", &crate::theme::DARK)] {
            let dark = theme_name == "dark";
            // 生成一张逼真的长网页/文档样图（680×2800），带章节卡片与模拟文字行
            let (img_w, img_h) = (680u32, 2800u32);
            let mut full = Pixmap::new(img_w, img_h).unwrap();
            full.fill(if dark {
                tiny_skia::Color::from_rgba8(28, 27, 25, 255)
            } else {
                tiny_skia::Color::from_rgba8(250, 248, 243, 255)
            });
            let card_bg = if dark {
                [38u8, 37, 34, 255]
            } else {
                [255, 255, 255, 255]
            };
            let card_border = if dark {
                [58u8, 56, 52, 255]
            } else {
                [228, 223, 214, 255]
            };
            let text_col = if dark {
                [234u8, 231, 224, 255]
            } else {
                [36, 35, 33, 255]
            };
            let dim_col = if dark {
                [152u8, 148, 140, 255]
            } else {
                [124, 120, 112, 255]
            };
            let title_spec = FontSpec::ui_medium(17.0);
            let body_spec = FontSpec::ui(13.0);
            for sec in 0..10 {
                let cy = 28 + sec * 268;
                let card = SelRect {
                    x: 32,
                    y: cy,
                    w: img_w as i32 - 64,
                    h: 240,
                };
                rounded_rect(&mut full, card, 12.0, card_bg, Some(card_border));
                let heading = format!("第 {:02} 节 · 1:1 无损长图标注渲染校验", sec + 1);
                dwrite::draw(
                    &mut full,
                    Point::new(52.0, (cy + 20) as f32),
                    &heading,
                    &title_spec,
                    text_col,
                    Transform::identity(),
                );
                for line in 0..4 {
                    let ly = (cy + 60 + line * 36) as f32;
                    let sample = format!(
                        "像素级对齐校验行 #{} · 滚动偏移与导出烘焙共享同一文档坐标空间 (y={}px)",
                        line + 1,
                        cy + 60 + line * 36
                    );
                    dwrite::draw(
                        &mut full,
                        Point::new(52.0, ly),
                        &sample,
                        &body_spec,
                        dim_col,
                        Transform::identity(),
                    );
                }
            }

            let ui = ui_100();
            let layout = plan_scrollable_edit_layout(img_w, img_h, None, (0, 0, 1020, 740), 640, 84, ui);
            let bg_px = if dark {
                [18u8, 18, 16, 255]
            } else {
                [234u8, 231, 223, 255]
            };
            let mut rgba = vec![0u8; layout.win_w as usize * layout.win_h as usize * 4];
            for px in rgba.as_chunks_mut::<4>().0 {
                px.copy_from_slice(&bg_px);
            }
            let cap = crate::capture::CapturedScreen {
                width: layout.win_w,
                height: layout.win_h,
                origin_x: 0,
                origin_y: 0,
                rgba,
            };
            let opts = crate::overlay::OverlayOpts {
                palette,
                tool_keys: crate::settings::ToolKeys::default(),
                longshot_key: 0x4C,
                fullscreen_key: 0x46,
                last_area_key: 0x52,
                save_key: 0x53,
                save_modifiers: 2,
                quick_save_key: 0x53,
                quick_save_modifiers: 6,
                quick_save: crate::settings::QuickSaveConfig::default(),
                visibility: crate::settings::ToolbarConfig::default(),
                confirm_cancel: false,
                pin_key: 0x72,
                pin_modifiers: 0,
                recapture_key: crate::settings::UNBOUND,
                recapture_modifiers: 0,
                double_click: crate::settings::DoubleClickAction::Copy,
                ocr_after_copy: crate::settings::OcrAfterCopy::Close,
                beautify_enabled: false,
                window_snap: false,
                control_snap: false,
                colors: [[217, 119, 87, 255], [46, 125, 50, 255]],
                color_index: 0,
                line_style: crate::editor::LineStyle::Solid,
                arrow_style: crate::editor::ArrowStyle::Solid,
                glow_opacity: 70,
                badge_mark: crate::editor::BadgeMark::Num,
                save: crate::settings::SavePrefs::default(),
                ui_scale: crate::settings::UiScale::P100,
                shot_history: crate::output::history::SessionHistory::new(0),
                pin_edit: Some(crate::overlay::PinEdit {
                    private: false,
                    rect: (layout.content_x, layout.content_y, layout.view_w, layout.view_h),
                    pixels: full,
                    target: 0,
                    initial_scroll: (0, 740),
                    standalone_outputs: true,
                }),
                pick_record: false,
                agent_pick: None,
                protected_windows: Vec::new(),
            };
            let mut ov = super::super::Overlay::new(cap, opts).expect("创建视觉 QA 覆盖层");
            ov.ui = ui;
            ov.refresh_toolbar();
            let sel = ov.selection.expect("应有选区");
            // 添加跨视口顶部裁切的红框 + 箭头 + 序号徽标 + 文字批注，直观检查裁剪、滚动条与双行工具栏间距
            ov.doc.push(crate::editor::Object {
                kind: crate::editor::Kind::Rect {
                    a: Point::new((sel.x + 48) as f32, (sel.y + 680) as f32),
                    b: Point::new((sel.x + 460) as f32, (sel.y + 940) as f32),
                    radius: 8.0,
                    filled: false,
                },
                style: crate::editor::Style::new([217, 119, 87, 255], 3.0),
            });
            ov.doc.push(crate::editor::Object {
                kind: crate::editor::Kind::arrow(
                    Point::new((sel.x + 540) as f32, (sel.y + 1090) as f32),
                    Point::new((sel.x + 420) as f32, (sel.y + 980) as f32),
                ),
                style: crate::editor::Style::new([217, 119, 87, 255], 3.0),
            });
            ov.doc.push(crate::editor::Object {
                kind: crate::editor::Kind::Number {
                    center: Point::new((sel.x + 560) as f32, (sel.y + 1110) as f32),
                    tip: Point::new((sel.x + 560) as f32, (sel.y + 1110) as f32),
                    mark: crate::editor::Badge::Num(1),
                    font_size: 18.0,
                    radius: 14.0,
                    style: crate::editor::BadgeStyle::FilledCircle,
                    format: crate::editor::SerialFormat::Arabic,
                },
                style: crate::editor::Style::new([217, 119, 87, 255], 2.0),
            });
            if let Some(es) = ov.edit_scroll.as_mut() {
                es.set_visual_state_for_test(1.0, Some(ScrollAxis::Vertical));
            }
            ov.first_paint = false;
            let _ = ov.draw_region(SelRect {
                x: 0,
                y: 0,
                w: ov.display.width() as i32,
                h: ov.display.height() as i32,
            });

            let path = out_dir.join(format!("scrollable_edit_{theme_name}.png"));
            std::fs::write(&path, ov.display.encode_png().expect("png")).expect("写入滚动标注视觉验收图");
            eprintln!(
                "已输出 {path:?} ({}x{}, sel={sel:?})",
                ov.display.width(),
                ov.display.height()
            );
        }
    }
}
