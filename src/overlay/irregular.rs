// SPDX-License-Identifier: GPL-3.0-only
//! 不规则选区（自由套索 / 多边形）与多窗口组合透明截图引擎：
//! - `CaptureMode` 模式状态机（矩形 / 套索 / 多边形 / 多窗口）
//! - `IrregularMask` 掩码几何变换（平移 / 等比缩放 / 紧致包围盒）与 straight RGBA 抗锯齿透明裁剪
//! - 自由套索抽稀采样、多边形顶点编辑与闭合判定、多窗口切换集合
//! - 顶部居中 Claude Editorial 模式切换胶囊（`ModePill`）布局、命中与绘制
//! - 实时套索 / 多边形 / 多窗口预览绘制与编号徽标渲染

mod mode_pill;
mod paint;
use tiny_skia::{FillRule, LineCap, LineJoin, Mask, Path, PathBuilder, Pixmap, Rect, Stroke, StrokeDash, Transform};

use super::geometry::{SelRect, expand_rect, in_rect, intersect_rect, union_rect};
#[cfg(test)]
use super::shape::rounded_rect;
use super::shape::{ACCENT, paint_of};
use super::surface::blit_region;
use super::ui::Ui;
use crate::editor::Point;
use crate::render::text::{self as dwrite, FontSpec};
use crate::theme::Palette;
use crate::theme::chrome::{ShadowStyle, draw_floating_surface};

/// 顶部模式胶囊的阴影脏区外扩像素（覆盖 `ShadowStyle::Compact` 投影与 1px 描边）。
pub(super) const MODE_PILL_SHADOW_PAD: i32 = 8;
/// 自由套索点抽稀最小欧氏距离（物理像素），保证路径顺滑且无冗余顶点。
pub const LASSO_MIN_DIST: f32 = 3.0;
/// 多边形点击起点闭合的吸附半径基准值（100% DPI，物理像素按 `Ui` 缩放）。
pub const POLYGON_CLOSE_RADIUS: f32 = 10.0;
/// 有效不规则多边形的最小面积（平方像素），拦截误触退化折线。
pub const MIN_POLYGON_AREA: f32 = 16.0;

const PILL_TOP_MARGIN_BASE: f32 = 18.0;
const PILL_SIDE_MARGIN_BASE: f32 = 12.0;
const PILL_PROTECTED_GAP_BASE: f32 = 10.0;
const PILL_H_BASE: f32 = 36.0;
const PILL_PAD_X_BASE: f32 = 5.0;
const PILL_PAD_Y_BASE: f32 = 4.0;
const PILL_SEG_GAP_BASE: f32 = 2.0;
const PILL_SEG_PAD_X_BASE: f32 = 9.0;
const PILL_ICON_SIZE_BASE: f32 = 12.0;
const PILL_ICON_GAP_BASE: f32 = 5.0;
const PILL_FONT_BASE: f32 = 12.5;
const PILL_KEYCAP_SIZE_BASE: f32 = 20.0;
const PILL_KEYCAP_FONT_BASE: f32 = 11.0;

/// 选区采集模式。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum CaptureMode {
    #[default]
    Rect,
    Freehand,
    Polygon,
    MultiWindow,
}

impl CaptureMode {
    /// 顶部模式胶囊从左到右展示的全部模式顺序。
    pub const ALL: [CaptureMode; 4] = [
        CaptureMode::Rect,
        CaptureMode::Freehand,
        CaptureMode::Polygon,
        CaptureMode::MultiWindow,
    ];

    /// 按 `Q` 键循环切换下一选区模式。
    pub const fn next(self) -> Self {
        match self {
            CaptureMode::Rect => CaptureMode::Freehand,
            CaptureMode::Freehand => CaptureMode::Polygon,
            CaptureMode::Polygon => CaptureMode::MultiWindow,
            CaptureMode::MultiWindow => CaptureMode::Rect,
        }
    }

    /// 模式在界面胶囊与轻提示中的中文标签。
    pub const fn label(self) -> &'static str {
        match self {
            CaptureMode::Rect => "矩形",
            CaptureMode::Freehand => "套索",
            CaptureMode::Polygon => "多边形",
            CaptureMode::MultiWindow => "多窗口",
        }
    }

    /// 当前模式是否启用窗口吸附预览。
    pub const fn uses_window_snap(self) -> bool {
        matches!(self, CaptureMode::Rect | CaptureMode::MultiWindow)
    }
}

/// 已确认选区的不规则透明掩码（覆盖层画布坐标系）。
#[derive(Clone, Debug, PartialEq)]
pub enum IrregularMask {
    /// 闭合多边形顶点列表（自由套索或多边形点选生成）。
    Polygon(Vec<(f32, f32)>),
    /// 组合截取的多个窗口矩形列表（窗口并集之外保持全透明）。
    Windows(Vec<SelRect>),
}

impl IrregularMask {
    /// 与选区框平移或方向键微调保持锁步平移。
    pub fn translate(&mut self, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        match self {
            IrregularMask::Polygon(pts) => {
                let (fx, fy) = (dx as f32, dy as f32);
                for (x, y) in pts {
                    *x += fx;
                    *y += fy;
                }
            }
            IrregularMask::Windows(rects) => {
                for r in rects {
                    r.x += dx;
                    r.y += dy;
                }
            }
        }
    }

    /// 选区框平移或手柄缩放时，把掩码坐标从 `old_sel` 等比映射到 `new_sel`。
    /// 尺寸未变时退化为精确整数平移，避免浮点累积误差。
    pub fn remap(&mut self, old_sel: SelRect, new_sel: SelRect) {
        if old_sel.w <= 0 || old_sel.h <= 0 || new_sel.w <= 0 || new_sel.h <= 0 {
            return;
        }
        if old_sel.w == new_sel.w && old_sel.h == new_sel.h {
            self.translate(new_sel.x - old_sel.x, new_sel.y - old_sel.y);
            return;
        }
        let sx = new_sel.w as f32 / old_sel.w as f32;
        let sy = new_sel.h as f32 / old_sel.h as f32;
        match self {
            IrregularMask::Polygon(pts) => {
                for (px, py) in pts {
                    *px = new_sel.x as f32 + (*px - old_sel.x as f32) * sx;
                    *py = new_sel.y as f32 + (*py - old_sel.y as f32) * sy;
                }
            }
            IrregularMask::Windows(rects) => {
                for r in rects {
                    let x0 = (new_sel.x as f32 + (r.x - old_sel.x) as f32 * sx).round() as i32;
                    let y0 = (new_sel.y as f32 + (r.y - old_sel.y) as f32 * sy).round() as i32;
                    let x1 = (new_sel.x as f32 + (r.x + r.w - old_sel.x) as f32 * sx).round() as i32;
                    let y1 = (new_sel.y as f32 + (r.y + r.h - old_sel.y) as f32 * sy).round() as i32;
                    r.x = x0;
                    r.y = y0;
                    r.w = (x1 - x0).max(1);
                    r.h = (y1 - y0).max(1);
                }
            }
        }
    }

    /// 计算掩码在画布 `(vw, vh)` 内裁剪后的紧致外接矩形。
    pub fn bounding_rect(&self, vw: i32, vh: i32) -> Option<SelRect> {
        if vw <= 0 || vh <= 0 {
            return None;
        }
        match self {
            IrregularMask::Polygon(pts) => {
                if pts.len() < 3 {
                    return None;
                }
                let mut min_x = f32::INFINITY;
                let mut min_y = f32::INFINITY;
                let mut max_x = f32::NEG_INFINITY;
                let mut max_y = f32::NEG_INFINITY;
                for &(x, y) in pts {
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                }
                if !min_x.is_finite() || !min_y.is_finite() || !max_x.is_finite() || !max_y.is_finite() {
                    return None;
                }
                let x0 = (min_x.floor() as i32).clamp(0, vw);
                let y0 = (min_y.floor() as i32).clamp(0, vh);
                let x1 = (max_x.ceil() as i32).clamp(0, vw);
                let y1 = (max_y.ceil() as i32).clamp(0, vh);
                (x1 > x0 && y1 > y0).then_some(SelRect {
                    x: x0,
                    y: y0,
                    w: x1 - x0,
                    h: y1 - y0,
                })
            }
            IrregularMask::Windows(rects) => {
                let mut x0 = i32::MAX;
                let mut y0 = i32::MAX;
                let mut x1 = i32::MIN;
                let mut y1 = i32::MIN;
                for r in rects {
                    if r.w <= 0 || r.h <= 0 {
                        continue;
                    }
                    x0 = x0.min(r.x);
                    y0 = y0.min(r.y);
                    x1 = x1.max(r.x + r.w);
                    y1 = y1.max(r.y + r.h);
                }
                if x0 == i32::MAX {
                    return None;
                }
                let cx0 = x0.clamp(0, vw);
                let cy0 = y0.clamp(0, vh);
                let cx1 = x1.clamp(0, vw);
                let cy1 = y1.clamp(0, vh);
                (cx1 > cx0 && cy1 > cy0).then_some(SelRect {
                    x: cx0,
                    y: cy0,
                    w: cx1 - cx0,
                    h: cy1 - cy0,
                })
            }
        }
    }

    /// 将不规则掩码作用于 straight RGBA 裁剪图 `cropped`（原点位于画布 `(sel.x, sel.y)`）：
    /// - `Polygon`：使用 `tiny_skia::Mask`（`FillRule::Winding` + 抗锯齿）平滑衰减边界 alpha，
    ///   保留原 straight RGB 不做二次预乘，杜绝透明边缘暗边与色偏；外部像素置 `[0, 0, 0, 0]`。
    /// - `Windows`：仅保留落入任一选中窗口矩形内的像素，窗口间隙与背景全部置 `[0, 0, 0, 0]`。
    pub fn apply_to_cropped(&self, cropped: &mut Pixmap, sel: SelRect) {
        let w = cropped.width();
        let h = cropped.height();
        if w == 0 || h == 0 {
            return;
        }
        match self {
            IrregularMask::Polygon(pts) => {
                let Some(mask) = build_polygon_mask(pts, w, h, sel.x as f32, sel.y as f32) else {
                    cropped.data_mut().fill(0);
                    return;
                };
                for (px, &cov) in cropped.data_mut().as_chunks_mut::<4>().0.iter_mut().zip(mask.data()) {
                    if cov == 0 {
                        *px = [0, 0, 0, 0];
                    } else if cov < 255 {
                        let new_a = ((px[3] as u32 * cov as u32 + 127) / 255) as u8;
                        if new_a == 0 {
                            *px = [0, 0, 0, 0];
                        } else {
                            // 保持 straight RGBA：只更新 alpha，不乘 RGB，PNG / WebP / Pin 均无暗边
                            px[3] = new_a;
                        }
                    }
                }
            }
            IrregularMask::Windows(rects) => {
                let (wi, hi) = (w as i32, h as i32);
                let mut keep = vec![0u8; (w as usize).saturating_mul(h as usize)];
                for r in rects {
                    let x0 = (r.x - sel.x).clamp(0, wi) as usize;
                    let y0 = (r.y - sel.y).clamp(0, hi) as usize;
                    let x1 = (r.x + r.w - sel.x).clamp(0, wi) as usize;
                    let y1 = (r.y + r.h - sel.y).clamp(0, hi) as usize;
                    if x1 > x0 && y1 > y0 {
                        for y in y0..y1 {
                            let row = y * w as usize;
                            keep[row + x0..row + x1].fill(255);
                        }
                    }
                }
                for (px, &cov) in cropped.data_mut().as_chunks_mut::<4>().0.iter_mut().zip(&keep) {
                    if cov == 0 {
                        *px = [0, 0, 0, 0];
                    }
                }
            }
        }
    }
}

/// 将 straight RGBA 像素图就地转为 premultiplied RGBA（供 tiny-skia 混合渲染与美化卡片使用）。
pub(crate) fn premultiply_in_place(pixmap: &mut Pixmap) {
    for px in pixmap.data_mut().as_chunks_mut::<4>().0 {
        let a = px[3] as u32;
        if a == 255 {
            continue;
        }
        if a == 0 {
            *px = [0, 0, 0, 0];
        } else {
            px[0] = ((px[0] as u32 * a + 127) / 255) as u8;
            px[1] = ((px[1] as u32 * a + 127) / 255) as u8;
            px[2] = ((px[2] as u32 * a + 127) / 255) as u8;
        }
    }
}

/// 将 premultiplied RGBA 像素图就地还原为 straight RGBA（供 PNG / WebP / 剪贴板 / 贴图入库使用）。
pub(crate) fn unpremultiply_in_place(pixmap: &mut Pixmap) {
    for px in pixmap.data_mut().as_chunks_mut::<4>().0 {
        let raw_a = px[3] as u32;
        if raw_a == 255 {
            continue;
        }
        if let Some(nz) = std::num::NonZeroU32::new(raw_a) {
            let a = nz.get();
            let half = a / 2;
            px[0] = ((px[0] as u32 * 255 + half) / nz).min(255) as u8;
            px[1] = ((px[1] as u32 * 255 + half) / nz).min(255) as u8;
            px[2] = ((px[2] as u32 * 255 + half) / nz).min(255) as u8;
        } else {
            *px = [0, 0, 0, 0];
        }
    }
}

/// 自由套索抽稀采样：与上一个采样点距离 `>= LASSO_MIN_DIST` 时追加顶点并返回 `true`。
pub fn sample_freehand_point(pts: &mut Vec<(f32, f32)>, pt: (f32, f32)) -> bool {
    if let Some(&(lx, ly)) = pts.last() {
        let dx = pt.0 - lx;
        let dy = pt.1 - ly;
        if dx * dx + dy * dy < LASSO_MIN_DIST * LASSO_MIN_DIST {
            return false;
        }
    }
    pts.push(pt);
    true
}

/// 多边形追加顶点：过滤与末顶点几乎重合（`< 1.5px`）的双击抖动点。
pub fn push_polygon_vertex(pts: &mut Vec<(f32, f32)>, pt: (f32, f32)) -> bool {
    if let Some(&(lx, ly)) = pts.last() {
        let dx = pt.0 - lx;
        let dy = pt.1 - ly;
        if dx * dx + dy * dy < 1.5 * 1.5 {
            return false;
        }
    }
    pts.push(pt);
    true
}

/// 弹出最后一个多边形顶点（`Backspace` / 右键步退）。
pub fn pop_vertex(pts: &mut Vec<(f32, f32)>) -> Option<(f32, f32)> {
    pts.pop()
}

/// 判定光标是否落入首个顶点的闭合吸附半径内（至少已有 3 个顶点时才允许闭合）。
pub fn near_polygon_start(pts: &[(f32, f32)], pt: (f32, f32), radius: f32) -> bool {
    if pts.len() < 3 {
        return false;
    }
    let (sx, sy) = pts[0];
    let dx = pt.0 - sx;
    let dy = pt.1 - sy;
    dx * dx + dy * dy <= radius * radius
}

/// 鞋带公式计算闭合多边形的绝对面积（平方像素）。
pub fn polygon_area(pts: &[(f32, f32)]) -> f32 {
    if pts.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0f64;
    for i in 0..pts.len() {
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[(i + 1) % pts.len()];
        sum += x0 as f64 * y1 as f64 - x1 as f64 * y0 as f64;
    }
    (sum.abs() * 0.5) as f32
}

/// 校验多边形是否非退化（至少 3 个顶点且面积 `>= MIN_POLYGON_AREA`）。
pub fn is_valid_polygon(pts: &[(f32, f32)]) -> bool {
    pts.len() >= 3 && polygon_area(pts) >= MIN_POLYGON_AREA
}

/// 多窗口列表开关：已选中（按 HWND 或矩形去重）则移出并返回 `false`，否则追加并返回 `true`。
pub fn toggle_multi_window(list: &mut Vec<(isize, SelRect)>, hwnd: isize, rect: SelRect) -> bool {
    let existing = list.iter().position(|&(h, r)| (hwnd != 0 && h == hwnd) || r == rect);
    if let Some(idx) = existing {
        list.remove(idx);
        false
    } else {
        list.push((hwnd, rect));
        true
    }
}

/// 计算点集（加可选光标橡皮筋终点）的脏区外框（含外扩余量）。
pub(super) fn points_dirty_rect(pts: &[(f32, f32)], extra: Option<(f32, f32)>, pad: i32) -> Option<SelRect> {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for &(x, y) in pts.iter().chain(extra.iter()) {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    if !min_x.is_finite() {
        return None;
    }
    let r = SelRect {
        x: min_x.floor() as i32,
        y: min_y.floor() as i32,
        w: (max_x.ceil() as i32 - min_x.floor() as i32).max(1),
        h: (max_y.ceil() as i32 - min_y.floor() as i32).max(1),
    };
    Some(expand_rect(r, pad))
}

/// 计算已选多窗口列表的合并脏区（含边框与左上角编号徽标余量）。
pub(super) fn multi_windows_dirty_rect(list: &[(isize, SelRect)], pad: i32) -> Option<SelRect> {
    let mut dirty = None;
    for &(_, r) in list {
        dirty = union_rect(dirty, Some(expand_rect(r, pad)));
    }
    dirty
}

/// 纯函数：清空未提交的套索 / 多边形 / 多窗口暂存状态并返回合并后的擦除脏区。
pub(super) fn drain_staging_dirty(
    lasso_pts: &mut Vec<(f32, f32)>,
    lasso_dragging: &mut bool,
    poly_pts: &mut Vec<(f32, f32)>,
    poly_hover: &mut Option<(f32, f32)>,
    multi_windows: &mut Vec<(isize, SelRect)>,
    pad: i32,
) -> Option<SelRect> {
    let mut dirty = None;
    if !lasso_pts.is_empty() {
        dirty = union_rect(dirty, points_dirty_rect(lasso_pts, None, pad));
        lasso_pts.clear();
    }
    *lasso_dragging = false;
    if !poly_pts.is_empty() {
        dirty = union_rect(dirty, points_dirty_rect(poly_pts, *poly_hover, pad));
        poly_pts.clear();
    }
    *poly_hover = None;
    if !multi_windows.is_empty() {
        dirty = union_rect(dirty, multi_windows_dirty_rect(multi_windows, pad));
        multi_windows.clear();
    }
    dirty
}

/// 纯函数：当快速选区（`F` / `Ctrl+A` / `R` / `Shift+R`）导致选区变化时清除陈旧的不规则掩码。
/// 返回 `true` 表示清除了原有掩码，调用方应立即重绘新选区以恢复完整不透明内容。
pub(super) fn clear_mask_on_selection_change(
    before: Option<SelRect>,
    after: Option<SelRect>,
    mask: &mut Option<IrregularMask>,
    drag_mask: &mut Option<IrregularMask>,
) -> bool {
    if before != after && (mask.is_some() || drag_mask.is_some()) {
        *mask = None;
        *drag_mask = None;
        true
    } else {
        false
    }
}

/// 构建多边形在指定局部原点 `(ox, oy)` 下的闭合抗锯齿 `tiny_skia::Mask`。
fn build_polygon_mask(pts: &[(f32, f32)], w: u32, h: u32, ox: f32, oy: f32) -> Option<Mask> {
    if pts.len() < 3 || w == 0 || h == 0 {
        return None;
    }
    let path = polygon_path(pts, ox, oy, true)?;
    let mut mask = Mask::new(w, h)?;
    mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
    Some(mask)
}

/// 构造平移 `(-ox, -oy)` 后的多边形路径。
fn polygon_path(pts: &[(f32, f32)], ox: f32, oy: f32, close: bool) -> Option<Path> {
    let &(x0, y0) = pts.first()?;
    let mut pb = PathBuilder::new();
    pb.move_to(x0 - ox, y0 - oy);
    for &(x, y) in &pts[1..] {
        pb.line_to(x - ox, y - oy);
    }
    if close {
        pb.close();
    }
    pb.finish()
}

pub(super) use paint::*;

pub use mode_pill::*;
/// 将 straight RGBA `src` 以预乘方式无暗边地合成到 `dst` 的 `(dx, dy)` 处（仅视觉 QA 用）。
#[cfg(test)]
fn composite_straight_over(dst: &mut Pixmap, src: &Pixmap, dx: i32, dy: i32) {
    let mut premul = src.clone();
    premultiply_in_place(&mut premul);
    let paint = tiny_skia::PixmapPaint {
        opacity: 1.0,
        blend_mode: tiny_skia::BlendMode::SourceOver,
        quality: tiny_skia::FilterQuality::Nearest,
    };
    dst.draw_pixmap(dx, dy, premul.as_ref(), &paint, Transform::identity(), None);
}

impl super::Overlay {
    /// 当前是否允许展示顶部选区模式胶囊（仅普通截图无选区阶段展示）。
    pub(super) fn mode_pill_eligible(&self) -> bool {
        self.selection.is_none() && !self.locked_selection && !self.pick_record && self.agent_pick.is_none()
    }

    /// 顶部模式胶囊当前是否应当绘制。
    pub(super) fn mode_pill_visible(&self) -> bool {
        self.mode_pill_eligible() && self.mode_pill.is_some() && !self.ocr_active()
    }

    /// 覆盖层显示前预计算并预绘顶部模式胶囊，避免首帧闪现。
    pub(super) fn prime_mode_pill_at_cursor(&mut self) {
        if !self.mode_pill_eligible() {
            return;
        }
        let mut pt = windows::Win32::Foundation::POINT::default();
        let cursor = if unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt) }.is_ok() {
            let x = pt.x - self.capture.origin_x;
            let y = pt.y - self.capture.origin_y;
            Some((x, y))
        } else {
            None
        };
        self.refresh_mode_pill(cursor, false);
    }

    /// 同步顶部模式胶囊布局与悬停状态，返回旧/新脏区列表（含阴影外扩）。
    pub(super) fn sync_mode_pill_state(&mut self, cursor: Option<(i32, i32)>) -> [Option<SelRect>; 2] {
        if let Some(pt) = cursor {
            self.protected_cursor = Some(pt);
        }
        let old_rect = self
            .mode_pill
            .as_ref()
            .map(|p| expand_rect(p.rect, MODE_PILL_SHADOW_PAD));
        let old_hover = self.mode_pill_hover;

        if !self.mode_pill_eligible() || self.ocr_active() {
            self.mode_pill = None;
            self.mode_pill_hover = None;
            return [old_rect, None];
        }

        let ref_pt = self.protected_cursor.unwrap_or((0, 0));
        let monitor = self.active_cursor_monitor_canvas_rect(ref_pt);
        let protected = if self.protected_hint_visible() {
            self.active_protected_rect
        } else {
            None
        };
        let next = layout_mode_pill(monitor, protected, self.multi_windows.len(), self.ui);
        let next_hover = self.protected_cursor.and_then(|(cx, cy)| next.hit(cx, cy));
        let unchanged = self.mode_pill.as_ref() == Some(&next) && old_hover == next_hover;
        if unchanged {
            return [None, None];
        }
        let new_rect = Some(expand_rect(next.rect, MODE_PILL_SHADOW_PAD));
        self.mode_pill = Some(next);
        self.mode_pill_hover = next_hover;
        [old_rect, new_rect]
    }

    /// 同步并增量重绘顶部模式胶囊（未变化时零开销）。
    pub(super) fn refresh_mode_pill(&mut self, cursor: Option<(i32, i32)>, present: bool) {
        let [old_dirty, new_dirty] = self.sync_mode_pill_state(cursor);
        let paint = |this: &mut Self, r: SelRect| {
            if present {
                this.repaint(r);
            } else {
                let _ = this.draw_region(r);
            }
        };
        match (old_dirty, new_dirty) {
            (Some(a), Some(b)) if intersect_rect(a, b).is_some() => {
                if let Some(u) = union_rect(Some(a), Some(b)) {
                    paint(self, u);
                }
            }
            (old, new) => {
                if let Some(a) = old {
                    paint(self, a);
                }
                if let Some(b) = new {
                    paint(self, b);
                }
            }
        }
    }

    /// 强制重绘当前模式胶囊（例如仅切换激活模式但胶囊外框尺寸未变时）。
    pub(super) fn repaint_mode_pill_now(&mut self) {
        let _ = self.sync_mode_pill_state(None);
        if let Some(pill) = self.mode_pill.as_ref() {
            let dirty = expand_rect(pill.rect, MODE_PILL_SHADOW_PAD);
            self.repaint(dirty);
        }
    }

    /// 光标位于顶部模式胶囊上时设置手型或箭头光标，返回是否已接管光标。
    pub(super) fn apply_mode_pill_cursor_at(&self, x: i32, y: i32) -> bool {
        if !self.mode_pill_visible() {
            return false;
        }
        let Some(pill) = self.mode_pill.as_ref() else {
            return false;
        };
        if !pill.contains(x, y) {
            return false;
        }
        let id = if pill.hit(x, y).is_some() {
            windows::Win32::UI::WindowsAndMessaging::IDC_HAND
        } else {
            windows::Win32::UI::WindowsAndMessaging::IDC_ARROW
        };
        unsafe {
            let cur = windows::Win32::UI::WindowsAndMessaging::LoadCursorW(None, id).unwrap_or_default();
            let _ = windows::Win32::UI::WindowsAndMessaging::SetCursor(Some(cur));
        }
        true
    }

    /// `WM_SETCURSOR` 入口：光标在顶部模式胶囊上时接管光标形状。
    pub(super) fn apply_mode_pill_cursor(&self, hwnd: windows::Win32::Foundation::HWND) -> bool {
        if !self.mode_pill_visible() {
            return false;
        }
        let mut pt = windows::Win32::Foundation::POINT::default();
        unsafe {
            if windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt).is_err() {
                return false;
            }
            let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt);
        }
        self.apply_mode_pill_cursor_at(pt.x, pt.y)
    }

    /// `Q` 键循环切换选区模式（顶部模式胶囊即时高亮激活段，不弹顶部重叠轻提示）。
    pub(super) fn cycle_capture_mode(&mut self) {
        if !self.mode_pill_eligible() {
            return;
        }
        let next = self.capture_mode.next();
        self.set_capture_mode(next);
    }

    /// 切换选区模式并清理未提交的临时轨迹 / 多窗口预选。
    pub(super) fn set_capture_mode(&mut self, mode: CaptureMode) {
        if self.capture_mode == mode {
            return;
        }
        let staging_dirty = self.clear_staging_irregular_dirty();
        self.capture_mode = mode;
        if !mode.uses_window_snap() {
            self.drop_snap();
        } else {
            if mode == CaptureMode::MultiWindow {
                let _ = self.snap.reset_to_window();
            }
            self.update_snap_at_cursor();
        }
        if let Some(d) = staging_dirty {
            self.repaint(d);
        }
        self.repaint_mode_pill_now();
    }

    /// 清空未提交的套索 / 多边形 / 多窗口预选并返回需要擦除的脏区。
    pub(super) fn clear_staging_irregular_dirty(&mut self) -> Option<SelRect> {
        let pad = self.ui.px(28.0);
        drain_staging_dirty(
            &mut self.lasso_pts,
            &mut self.lasso_dragging,
            &mut self.poly_pts,
            &mut self.poly_hover,
            &mut self.multi_windows,
            pad,
        )
    }

    /// 确认自由套索或多边形点选，生成紧致选区与透明掩码并进入标注调整态。
    pub(super) fn commit_polygon_points(&mut self, pts: Vec<(f32, f32)>, old_dirty: Option<SelRect>) {
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        if is_valid_polygon(&pts) {
            let mask = IrregularMask::Polygon(pts);
            if let Some(sel) = mask.bounding_rect(vw, vh)
                && sel.w >= 2
                && sel.h >= 2
            {
                self.irregular_mask = Some(mask);
                self.drag_orig_mask = None;
                // 闭合点击不得置位双击完成判据，防止双击起点闭合时误触发直接复制退出
                self.down_started_draw = false;
                self.set_selected(None);
                self.phase = super::interaction::Phase::Adjusting;
                self.remember_selection(sel);
                self.region_hist_idx = None;
                self.set_selection(Some(sel));
                self.sync_magnifier_visibility();
                if let Some(d) = old_dirty {
                    self.repaint(d);
                }
                return;
            }
        }
        if let Some(d) = old_dirty {
            self.repaint(d);
        }
    }

    /// 闭合当前多边形顶点列表并进入调整态。
    pub(super) fn commit_polygon(&mut self) {
        let pad = self.ui.px(18.0);
        let old_dirty = points_dirty_rect(&self.poly_pts, self.poly_hover, pad);
        let pts = std::mem::take(&mut self.poly_pts);
        self.poly_hover = None;
        self.commit_polygon_points(pts, old_dirty);
    }

    /// 弹出多边形最后一个顶点（`Backspace` / 右键）。
    pub(super) fn pop_polygon_vertex(&mut self) -> bool {
        if self.poly_pts.is_empty() {
            return false;
        }
        let pad = self.ui.px(18.0);
        let old_dirty = points_dirty_rect(&self.poly_pts, self.poly_hover, pad);
        let _ = pop_vertex(&mut self.poly_pts);
        if self.poly_pts.is_empty() {
            self.poly_hover = None;
        }
        let new_dirty = points_dirty_rect(&self.poly_pts, self.poly_hover, pad);
        if let Some(d) = union_rect(old_dirty, new_dirty) {
            self.repaint(d);
        }
        true
    }

    /// 在 `(x, y)` 处切换一个窗口加入/移出多窗口组合（支持 `MultiWindow` 单击与 `Rect` 下的 `Ctrl+单击`）。
    pub(super) fn toggle_multi_window_at(&mut self, x: i32, y: i32) -> bool {
        self.snap.finish_anim();
        let hit = if let Some(win) = self.snap.window()
            && win.contains(x, y)
            && self.snap.hwnd() != 0
        {
            Some((self.snap.hwnd(), win))
        } else {
            self.window_at_canvas(x, y)
        };
        let Some((hwnd, rect)) = hit else {
            return false;
        };
        let pad = self.ui.px(28.0);
        let old_dirty = multi_windows_dirty_rect(&self.multi_windows, pad);
        if self.capture_mode != CaptureMode::MultiWindow {
            self.capture_mode = CaptureMode::MultiWindow;
            let _ = self.snap.reset_to_window();
        }
        let _ = toggle_multi_window(&mut self.multi_windows, hwnd, rect);
        let new_dirty = union_rect(
            multi_windows_dirty_rect(&self.multi_windows, pad),
            Some(expand_rect(rect, pad)),
        );
        if let Some(d) = union_rect(old_dirty, new_dirty) {
            self.repaint(d);
        }
        self.repaint_mode_pill_now();
        true
    }

    /// 确认多窗口组合：计算并集紧致选区与透明掩码，进入标注调整态。
    pub(super) fn commit_multi_windows(&mut self) {
        if self.multi_windows.is_empty() {
            return;
        }
        let pad = self.ui.px(28.0);
        let old_dirty = multi_windows_dirty_rect(&self.multi_windows, pad);
        let rects: Vec<SelRect> = self.multi_windows.drain(..).map(|(_, r)| r).collect();
        let (cand, win) = self.snap.clear();
        let (vw, vh) = (self.display.width() as i32, self.display.height() as i32);
        let mask = IrregularMask::Windows(rects);
        if let Some(sel) = mask.bounding_rect(vw, vh) {
            self.irregular_mask = Some(mask);
            self.drag_orig_mask = None;
            self.down_started_draw = false;
            self.set_selected(None);
            self.phase = super::interaction::Phase::Adjusting;
            self.remember_selection(sel);
            self.region_hist_idx = None;
            self.set_selection(Some(sel));
            self.sync_magnifier_visibility();
            self.repaint_snap(cand, None, [win, None], true);
            if let Some(d) = old_dirty {
                self.repaint(d);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::Color;

    fn px(pm: &Pixmap, x: u32, y: u32) -> [u8; 4] {
        let o = ((y * pm.width() + x) * 4) as usize;
        let d = pm.data();
        [d[o], d[o + 1], d[o + 2], d[o + 3]]
    }

    #[test]
    fn capture_mode_cycles_and_has_expected_labels() {
        assert_eq!(CaptureMode::default(), CaptureMode::Rect);
        assert_eq!(CaptureMode::Rect.label(), "矩形");
        assert_eq!(CaptureMode::Freehand.label(), "套索");
        assert_eq!(CaptureMode::Polygon.label(), "多边形");
        assert_eq!(CaptureMode::MultiWindow.label(), "多窗口");

        let mut m = CaptureMode::Rect;
        m = m.next();
        assert_eq!(m, CaptureMode::Freehand);
        assert!(!m.uses_window_snap());
        m = m.next();
        assert_eq!(m, CaptureMode::Polygon);
        assert!(!m.uses_window_snap());
        m = m.next();
        assert_eq!(m, CaptureMode::MultiWindow);
        assert!(m.uses_window_snap());
        m = m.next();
        assert_eq!(m, CaptureMode::Rect);
        assert!(m.uses_window_snap());
    }

    #[test]
    fn freehand_sampler_and_polygon_helpers_behave_cleanly() {
        let mut pts = Vec::new();
        assert!(sample_freehand_point(&mut pts, (10.0, 10.0)));
        assert!(!sample_freehand_point(&mut pts, (11.0, 11.0)), "距离 < 3px 应被抽稀");
        assert!(sample_freehand_point(&mut pts, (14.0, 10.0)), "距离 >= 3px 应保留");
        assert_eq!(pts.len(), 2);

        let mut poly = Vec::new();
        assert!(push_polygon_vertex(&mut poly, (10.0, 10.0)));
        assert!(!push_polygon_vertex(&mut poly, (10.5, 10.5)), "重复抖动点应过滤");
        assert!(push_polygon_vertex(&mut poly, (110.0, 10.0)));
        assert!(!near_polygon_start(&poly, (10.0, 10.0), 10.0), "不足 3 个顶点不能闭合");
        assert!(!is_valid_polygon(&poly), "少于 3 个顶点应判为退化");
        assert!(push_polygon_vertex(&mut poly, (60.0, 90.0)));
        assert!(near_polygon_start(&poly, (15.0, 14.0), 10.0), "10px 内应吸附到起点");
        assert!(!near_polygon_start(&poly, (30.0, 10.0), 10.0), "超距不应吸附");
        assert!(is_valid_polygon(&poly));
        assert_eq!(pop_vertex(&mut poly), Some((60.0, 90.0)));
        assert_eq!(poly.len(), 2);

        // 共线退化多边形面积为 0，应拦截
        let collinear = vec![(0.0, 0.0), (50.0, 0.0), (100.0, 0.0)];
        assert!(!is_valid_polygon(&collinear));
    }

    #[test]
    fn convex_and_concave_polygon_mask_preserves_straight_rgb_and_aa_edge() {
        // 凹多边形（L 形 + 斜切边），检查内部不透明、凹口外部全透明、斜边存在抗锯齿半透明且直通 RGB 不变暗
        let sel = SelRect {
            x: 100,
            y: 50,
            w: 120,
            h: 120,
        };
        let pts = vec![
            (110.0, 60.0),  // 局部 (10, 10)
            (210.0, 60.0),  // 局部 (110, 10)
            (210.0, 100.0), // 局部 (110, 50)
            (150.0, 100.0), // 局部 (50, 50) 凹入拐点
            (150.0, 160.0), // 局部 (50, 110)
            (110.0, 120.0), // 局部 (10, 70) 斜边制造抗锯齿像素
        ];
        let mask = IrregularMask::Polygon(pts);
        let mut pm = Pixmap::new(sel.w as u32, sel.h as u32).unwrap();
        pm.fill(Color::from_rgba8(240, 220, 200, 255));
        mask.apply_to_cropped(&mut pm, sel);

        // 内部点 (25, 25) 保持完整不透明原色
        assert_eq!(px(&pm, 25, 25), [240, 220, 200, 255]);
        // 凹口外部 (85, 85) 必须全透明零像素
        assert_eq!(px(&pm, 85, 85), [0, 0, 0, 0]);
        // 左上外角 (2, 2) 必须全透明
        assert_eq!(px(&pm, 2, 2), [0, 0, 0, 0]);

        // 斜边 (10, 70) -> (50, 110) 附近应存在 0 < alpha < 255 的抗锯齿像素，且 straight RGB 仍精确为 [240, 220, 200]
        let mut aa_count = 0usize;
        for y in 68..112 {
            for x in 8..52 {
                let p = px(&pm, x, y);
                if p[3] > 0 && p[3] < 255 {
                    assert_eq!(
                        &p[0..3],
                        &[240, 220, 200],
                        "抗锯齿边界 ({x},{y}) 必须维持 straight RGB 无暗边衰减，实际 {p:?}"
                    );
                    aa_count += 1;
                }
            }
        }
        assert!(aa_count >= 10, "斜边应生成平滑抗锯齿过渡像素，实际仅 {aa_count} 个");
    }

    #[test]
    fn multi_window_union_leaves_disjoint_gap_transparent() {
        let w1 = SelRect {
            x: 20,
            y: 30,
            w: 60,
            h: 50,
        };
        let w2 = SelRect {
            x: 110,
            y: 40,
            w: 70,
            h: 60,
        };
        let mask = IrregularMask::Windows(vec![w1, w2]);
        let sel = mask.bounding_rect(400, 300).expect("并集包围盒应有效");
        assert_eq!(
            sel,
            SelRect {
                x: 20,
                y: 30,
                w: 160,
                h: 70,
            }
        );

        let mut pm = Pixmap::new(sel.w as u32, sel.h as u32).unwrap();
        pm.fill(Color::from_rgba8(80, 140, 210, 255));
        mask.apply_to_cropped(&mut pm, sel);

        // 窗口 1 内部保留原像素
        assert_eq!(px(&pm, 10, 10), [80, 140, 210, 255]);
        // 窗口 2 内部保留原像素
        assert_eq!(px(&pm, 120, 30), [80, 140, 210, 255]);
        // 两窗口之间的空白间隙 (x=80..110 -> 局部 60..90) 必须完全透明
        assert_eq!(px(&pm, 75, 25), [0, 0, 0, 0]);
        // 窗口 2 上方的空白台阶 (局部 x=120, y=5) 必须完全透明
        assert_eq!(px(&pm, 120, 5), [0, 0, 0, 0]);
    }

    #[test]
    fn mask_translate_and_remap_keep_bounding_box_consistent() {
        let mut poly = IrregularMask::Polygon(vec![(10.0, 20.0), (110.0, 20.0), (110.0, 80.0), (10.0, 80.0)]);
        let b0 = poly.bounding_rect(500, 500).unwrap();
        poly.translate(25, -10);
        let b1 = poly.bounding_rect(500, 500).unwrap();
        assert_eq!(
            b1,
            SelRect {
                x: b0.x + 25,
                y: b0.y - 10,
                w: b0.w,
                h: b0.h,
            }
        );

        // 等比缩放重映射后包围盒精确对齐新选区
        let target = SelRect {
            x: 50,
            y: 40,
            w: 200,
            h: 120,
        };
        poly.remap(b1, target);
        assert_eq!(poly.bounding_rect(500, 500), Some(target));

        // Windows 同样保持 translate 与 remap 一致
        let mut wins = IrregularMask::Windows(vec![
            SelRect {
                x: 10,
                y: 10,
                w: 40,
                h: 40,
            },
            SelRect {
                x: 60,
                y: 20,
                w: 50,
                h: 40,
            },
        ]);
        let wb0 = wins.bounding_rect(500, 500).unwrap();
        wins.translate(15, 20);
        let wb1 = wins.bounding_rect(500, 500).unwrap();
        assert_eq!(
            wb1,
            SelRect {
                x: wb0.x + 15,
                y: wb0.y + 20,
                w: wb0.w,
                h: wb0.h,
            }
        );
    }

    #[test]
    fn mode_pill_layout_hit_tests_and_nudges_below_protected_warning() {
        let ui = Ui::from_dpi(96);
        let mon = SelRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        };
        let plain = layout_mode_pill(mon, None, 0, ui);
        assert!(plain.confirm.is_none());
        assert_eq!(plain.rect.y, ui.px(PILL_TOP_MARGIN_BASE));
        assert!((plain.rect.x + plain.rect.w / 2 - 960).abs() <= 2);

        for &(mode, seg) in &plain.segments {
            let cx = seg.x + seg.w / 2;
            let cy = seg.y + seg.h / 2;
            assert_eq!(plain.hit(cx, cy), Some(ModePillHit::Mode(mode)));
        }
        assert_eq!(plain.hit(plain.rect.x - 10, plain.rect.y), None);

        // 多窗口计数 >= 1 时出现完成按钮，且在防截屏保护胶囊下方避让
        let prot = SelRect {
            x: 640,
            y: 18,
            w: 640,
            h: 34,
        };
        let with_multi = layout_mode_pill(mon, Some(prot), 2, ui);
        assert!(
            with_multi.rect.y >= prot.y + prot.h + ui.px(PILL_PROTECTED_GAP_BASE),
            "模式胶囊应避让到防截屏保护提示下方：{:?} vs {prot:?}",
            with_multi.rect
        );
        let cta = with_multi.confirm.expect("多窗口已选 2 个时应显示完成按钮");
        assert_eq!(
            with_multi.hit(cta.x + cta.w / 2, cta.y + cta.h / 2),
            Some(ModePillHit::ConfirmMultiWindow)
        );
        assert!(with_multi.rect.w > plain.rect.w);

        // 多窗口开关去重测试
        let mut picked = Vec::new();
        let r1 = SelRect {
            x: 10,
            y: 10,
            w: 100,
            h: 80,
        };
        let r2 = SelRect {
            x: 200,
            y: 40,
            w: 120,
            h: 90,
        };
        assert!(toggle_multi_window(&mut picked, 101, r1));
        assert!(toggle_multi_window(&mut picked, 202, r2));
        assert_eq!(picked.len(), 2);
        assert!(!toggle_multi_window(&mut picked, 101, r1), "再次点击已选窗口应取消选中");
        assert_eq!(picked, vec![(202, r2)]);
    }

    #[test]
    fn premultiply_and_unpremultiply_roundtrip_without_halo() {
        let mut pm = Pixmap::new(3, 1).unwrap();
        pm.data_mut().copy_from_slice(&[
            255, 255, 255, 128, // 半透明纯白
            217, 119, 87, 180, // 半透明陶土
            0, 0, 0, 0, // 全透明
        ]);
        premultiply_in_place(&mut pm);
        assert_eq!(px(&pm, 0, 0), [128, 128, 128, 128]);
        assert_eq!(px(&pm, 2, 0), [0, 0, 0, 0]);
        unpremultiply_in_place(&mut pm);
        assert_eq!(px(&pm, 0, 0), [255, 255, 255, 128]);
        let p1 = px(&pm, 1, 0);
        assert!((p1[0] as i32 - 217).abs() <= 1);
        assert!((p1[1] as i32 - 119).abs() <= 1);
        assert!((p1[2] as i32 - 87).abs() <= 1);
        assert_eq!(p1[3], 180);
    }

    #[test]
    fn quick_select_clears_staging_dirty_and_stale_irregular_mask() {
        // 1) 未提交的多边形与多窗口在切入快速选区时全部清空，并返回覆盖全部旧痕迹的合并脏区
        let mut lasso = vec![(10.0, 20.0), (40.0, 50.0)];
        let mut lasso_dragging = true;
        let mut poly = vec![(100.0, 100.0), (220.0, 140.0)];
        let mut poly_hover = Some((260.0, 190.0));
        let mut multi = vec![(
            42isize,
            SelRect {
                x: 400,
                y: 60,
                w: 180,
                h: 120,
            },
        )];
        let dirty = drain_staging_dirty(
            &mut lasso,
            &mut lasso_dragging,
            &mut poly,
            &mut poly_hover,
            &mut multi,
            20,
        )
        .expect("存在暂存图形时应返回擦除脏区");
        assert!(lasso.is_empty());
        assert!(!lasso_dragging);
        assert!(poly.is_empty());
        assert!(poly_hover.is_none());
        assert!(multi.is_empty());
        assert!(dirty.x <= 10 && dirty.y <= 20);
        assert!(dirty.x + dirty.w >= 580 && dirty.y + dirty.h >= 190);
        assert_eq!(
            drain_staging_dirty(
                &mut lasso,
                &mut lasso_dragging,
                &mut poly,
                &mut poly_hover,
                &mut multi,
                20
            ),
            None,
            "空暂存态不应产生多余脏区"
        );

        // 2) Ctrl+A 二段扩选或 R/Shift+R 历史切换改变选区时，陈旧的不规则掩码必须被清除
        let mon = SelRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        };
        let virtual_full = SelRect {
            x: 0,
            y: 0,
            w: 3840,
            h: 1080,
        };
        let mut mask = Some(IrregularMask::Polygon(vec![(0.0, 0.0), (1920.0, 0.0), (960.0, 1080.0)]));
        let mut drag_mask = mask.clone();
        assert!(
            !clear_mask_on_selection_change(Some(mon), Some(mon), &mut mask, &mut drag_mask),
            "选区未变化时不应误清掩码"
        );
        assert!(mask.is_some());
        assert!(
            clear_mask_on_selection_change(Some(mon), Some(virtual_full), &mut mask, &mut drag_mask),
            "选区被 Ctrl+A 扩选后应立即清除陈旧不规则掩码"
        );
        assert!(mask.is_none());
        assert!(drag_mask.is_none());
    }

    fn fill_checkerboard(pm: &mut Pixmap, rect: SelRect, cell: i32, dark: bool) {
        let c0 = if dark {
            [38u8, 38, 36, 255]
        } else {
            [248u8, 246, 240, 255]
        };
        let c1 = if dark {
            [48u8, 48, 45, 255]
        } else {
            [234u8, 230, 221, 255]
        };
        let (pw, ph) = (pm.width() as i32, pm.height() as i32);
        let stride = pw as usize;
        let data = pm.data_mut();
        for y in rect.y..(rect.y + rect.h).min(ph) {
            for x in rect.x..(rect.x + rect.w).min(pw) {
                if x < 0 || y < 0 {
                    continue;
                }
                let odd = (((x - rect.x) / cell) + ((y - rect.y) / cell)) & 1 != 0;
                let col = if odd { c1 } else { c0 };
                let o = (y as usize * stride + x as usize) * 4;
                data[o..o + 4].copy_from_slice(&col);
            }
        }
    }

    fn draw_mock_window(pm: &mut Pixmap, r: SelRect, title: &str, dark: bool, accent_tint: [u8; 4], ui: Ui) {
        let bg = if dark { [42, 42, 40, 255] } else { [252, 251, 248, 255] };
        let title_bg = if dark { [52, 51, 48, 255] } else { [241, 238, 231, 255] };
        let border = if dark { [82, 80, 75, 255] } else { [214, 210, 200, 255] };
        let text = if dark { [244, 242, 236, 255] } else { [26, 26, 24, 255] };
        let muted = if dark {
            [168, 165, 156, 255]
        } else {
            [112, 110, 104, 255]
        };

        rounded_rect(pm, r, 0.0, bg, Some(border));
        let bar_h = ui.px(32.0);
        let bar = SelRect {
            x: r.x + 1,
            y: r.y + 1,
            w: r.w - 2,
            h: bar_h,
        };
        rounded_rect(pm, bar, 0.0, title_bg, None);
        let spec = FontSpec::ui_medium(ui.f(11.5));
        let (_, th) = dwrite::measure(title, &spec);
        dwrite::draw(
            pm,
            Point::new(r.x as f32 + ui.f(44.0), r.y as f32 + (bar_h as f32 - th) * 0.5),
            title,
            &spec,
            text,
            Transform::identity(),
        );
        // 模拟内容卡片行
        let content_y = r.y + bar_h + ui.px(16.0);
        let pill = SelRect {
            x: r.x + ui.px(18.0),
            y: content_y,
            w: (r.w - ui.px(36.0)).max(20),
            h: ui.px(36.0),
        };
        rounded_rect(pm, pill, ui.f(8.0), accent_tint, None);
        for row in 0..4 {
            let line_w = (r.w - ui.px(52.0) - row * ui.px(24.0)).max(ui.px(50.0));
            let lr = SelRect {
                x: r.x + ui.px(18.0),
                y: content_y + ui.px(52.0) + row * ui.px(20.0),
                w: line_w,
                h: ui.px(8.0),
            };
            rounded_rect(pm, lr, ui.f(4.0), [muted[0], muted[1], muted[2], 78], None);
        }
    }

    /// 视觉验收：`cargo test irregular_multiwin_visual_dump -- --ignored --nocapture`
    /// 输出浅色与深色两张 PNG 至 `%TEMP%\loupe-visual-qa\irregular_{light,dark}.png`，
    /// 展示顶部选区模式胶囊（含「完成 (2)」）、左侧抗锯齿不规则多边形透明抠图、右侧双窗口组合编号透明截图。
    #[test]
    #[ignore]
    fn irregular_multiwin_visual_dump() {
        let dir = std::env::var_os("LOUPE_QA_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("loupe-visual-qa"));
        std::fs::create_dir_all(&dir).expect("创建 visual QA 目录失败");

        let ui = Ui::from_dpi(144);
        let canvas_w = 1360i32;
        let canvas_h = 640i32;
        let mon = SelRect {
            x: 0,
            y: 0,
            w: canvas_w,
            h: canvas_h,
        };
        let pill_layout = layout_mode_pill(mon, None, 2, ui);

        for (tag, pal, dark, bg) in [
            ("light", &crate::theme::LIGHT, false, [236u8, 233, 226, 255]),
            ("dark", &crate::theme::DARK, true, [24u8, 24, 23, 255]),
        ] {
            let mut pm = Pixmap::new(canvas_w as u32, canvas_h as u32).unwrap();
            pm.fill(Color::from_rgba8(bg[0], bg[1], bg[2], bg[3]));

            // 1) 顶部 Claude Editorial 选区模式胶囊（矩形 | 套索 | 多边形 | 多窗口 | 完成 (2)）
            draw_mode_pill(&mut pm, &pill_layout, CaptureMode::MultiWindow, None, pal, ui);

            let card_y = pill_layout.rect.y + pill_layout.rect.h + 24;
            let card_h = canvas_h - card_y - 28;
            let left_card = SelRect {
                x: 32,
                y: card_y,
                w: 632,
                h: card_h,
            };
            let right_card = SelRect {
                x: 696,
                y: card_y,
                w: 632,
                h: card_h,
            };

            let header_spec = FontSpec::ui_medium(ui.f(13.0));
            let sub_spec = FontSpec::mono_medium(ui.f(10.5));
            let header_h = ui.px(40.0);

            for (card, title, badge) in [
                (left_card, "不规则多边形 / 自由套索透明抠图", "ANTI-ALIASED ALPHA"),
                (right_card, "多窗口组合透明截图（含间隙透明）", "2 WINDOWS UNION"),
            ] {
                draw_floating_surface(
                    &mut pm,
                    card,
                    ui.f(12.0),
                    pal.bg,
                    Some(pal.border),
                    ui.scale(),
                    ShadowStyle::Compact,
                );
                let (_, th) = dwrite::measure(title, &header_spec);
                dwrite::draw(
                    &mut pm,
                    Point::new(card.x as f32 + 18.0, card.y as f32 + (header_h as f32 - th) * 0.5),
                    title,
                    &header_spec,
                    pal.text,
                    Transform::identity(),
                );
                let (bw, bh) = dwrite::measure(badge, &sub_spec);
                let pill_r = SelRect {
                    x: card.x + card.w - bw.ceil() as i32 - 34,
                    y: card.y + (header_h - (bh.ceil() as i32 + 10)) / 2,
                    w: bw.ceil() as i32 + 18,
                    h: bh.ceil() as i32 + 10,
                };
                rounded_rect(&mut pm, pill_r, ui.f(5.0), pal.accent_soft, None);
                dwrite::draw(
                    &mut pm,
                    Point::new(pill_r.x as f32 + 9.0, pill_r.y as f32 + 5.0),
                    badge,
                    &sub_spec,
                    pal.accent_text,
                    Transform::identity(),
                );
            }

            // 2) 左侧：不规则多边形裁剪覆盖棋盘格，直观验证平滑抗锯齿透明边缘（无暗边）
            let left_view = SelRect {
                x: left_card.x + 16,
                y: left_card.y + header_h + 4,
                w: left_card.w - 32,
                h: left_card.h - header_h - 20,
            };
            fill_checkerboard(&mut pm, left_view, 14, dark);
            let mut art = Pixmap::new(left_view.w as u32, left_view.h as u32).unwrap();
            // 暖色渐变艺术底图 + 白色高光卡片，方便肉眼检视浅色边缘无暗边
            for y in 0..art.height() {
                for x in 0..art.width() {
                    let tx = x as f32 / art.width().max(1) as f32;
                    let ty = y as f32 / art.height().max(1) as f32;
                    let r = (242.0 - 38.0 * tx + 10.0 * ty).clamp(0.0, 255.0) as u8;
                    let g = (186.0 - 46.0 * ty + 24.0 * tx).clamp(0.0, 255.0) as u8;
                    let b = (140.0 + 78.0 * ty - 28.0 * tx).clamp(0.0, 255.0) as u8;
                    let o = ((y * art.width() + x) * 4) as usize;
                    art.data_mut()[o..o + 4].copy_from_slice(&[r, g, b, 255]);
                }
            }
            // 在底图内放一张亮象牙信息卡片，穿过斜边检验抗锯齿边界质量
            rounded_rect(
                &mut art,
                SelRect {
                    x: 105,
                    y: 120,
                    w: 370,
                    h: 190,
                },
                14.0,
                [250, 249, 245, 255],
                Some([217, 119, 87, 255]),
            );
            let card_title = FontSpec::ui_medium(ui.f(15.0));
            dwrite::draw(
                &mut art,
                Point::new(142.0, 162.0),
                "Loupe v0.20 · 套索与多边形抠图",
                &card_title,
                [20, 20, 19, 255],
                Transform::identity(),
            );
            let card_body = FontSpec::mono_medium(ui.f(12.0));
            dwrite::draw(
                &mut art,
                Point::new(142.0, 204.0),
                "Straight RGBA · 0 Dark Halo",
                &card_body,
                [181, 86, 54, 255],
                Transform::identity(),
            );

            let poly_local = vec![
                (88.0f32, 48.0),
                (320.0, 28.0),
                (518.0, 96.0),
                (476.0, 232.0),
                (542.0, 368.0),
                (310.0, 408.0),
                (238.0, 312.0),
                (76.0, 342.0),
                (128.0, 206.0),
            ];
            let local_sel = SelRect {
                x: 0,
                y: 0,
                w: left_view.w,
                h: left_view.h,
            };
            let poly_mask = IrregularMask::Polygon(poly_local.clone());
            poly_mask.apply_to_cropped(&mut art, local_sel);
            composite_straight_over(&mut pm, &art, left_view.x, left_view.y);

            let poly_canvas: Vec<(f32, f32)> = poly_local
                .iter()
                .map(|&(px, py)| (px + left_view.x as f32, py + left_view.y as f32))
                .collect();
            draw_confirmed_mask_outline(&mut pm, &IrregularMask::Polygon(poly_canvas.clone()), ui);
            for &pt in &poly_canvas {
                draw_vertex_dot(&mut pm, pt, false, ui);
            }

            // 3) 右侧：两张错开窗口并集裁剪（中间棋盘格透明间隙）+ 2px 陶土边框与编号徽标 1 / 2
            let right_view = SelRect {
                x: right_card.x + 16,
                y: right_card.y + header_h + 4,
                w: right_card.w - 32,
                h: right_card.h - header_h - 20,
            };
            fill_checkerboard(&mut pm, right_view, 14, dark);

            let mut desktop = Pixmap::new(right_view.w as u32, right_view.h as u32).unwrap();
            desktop.fill(Color::from_rgba8(60, 75, 92, 255));
            let w1_local = SelRect {
                x: 24,
                y: 30,
                w: 266,
                h: 260,
            };
            let w2_local = SelRect {
                x: 326,
                y: 120,
                w: 248,
                h: 274,
            };
            draw_mock_window(&mut desktop, w1_local, "editor.rs - Loupe", dark, pal.accent_soft, ui);
            draw_mock_window(
                &mut desktop,
                w2_local,
                "Terminal - PowerShell",
                dark,
                pal.success_soft,
                ui,
            );

            let win_mask = IrregularMask::Windows(vec![w1_local, w2_local]);
            win_mask.apply_to_cropped(
                &mut desktop,
                SelRect {
                    x: 0,
                    y: 0,
                    w: right_view.w,
                    h: right_view.h,
                },
            );
            composite_straight_over(&mut pm, &desktop, right_view.x, right_view.y);

            let picked = vec![
                (
                    1isize,
                    SelRect {
                        x: right_view.x + w1_local.x,
                        y: right_view.y + w1_local.y,
                        w: w1_local.w,
                        h: w1_local.h,
                    },
                ),
                (
                    2isize,
                    SelRect {
                        x: right_view.x + w2_local.x,
                        y: right_view.y + w2_local.y,
                        w: w2_local.w,
                        h: w2_local.h,
                    },
                ),
            ];
            draw_multi_windows(&mut pm, right_view, &picked, ui);

            let out = dir.join(format!("irregular_{tag}.png"));
            crate::output::save_png(&pm, &out).expect("保存 visual QA PNG 失败");
            println!("saved {}", out.display());
        }
    }

    /// 构造无窗口依赖的内存 `Overlay`（用于端到端回归套索 / 多边形 / 多窗口闭合与放大镜交互）。
    fn test_overlay(w: u32, h: u32, fill: [u8; 4]) -> super::super::Overlay {
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            rgba.extend_from_slice(&fill);
        }
        let cfg = crate::settings::Config::default();
        let opts = super::super::OverlayOpts {
            palette: &crate::theme::LIGHT,
            tool_keys: cfg.tool_keys,
            longshot_key: cfg.hotkey.longshot_key,
            fullscreen_key: cfg.hotkey.fullscreen_key,
            last_area_key: cfg.hotkey.last_area_key,
            save_key: cfg.hotkey.save_key,
            save_modifiers: cfg.hotkey.save_modifiers,
            quick_save_key: cfg.hotkey.quick_save_key,
            quick_save_modifiers: cfg.hotkey.quick_save_modifiers,
            quick_save: cfg.quick_save,
            visibility: cfg.toolbar,
            confirm_cancel: cfg.confirm_cancel,
            pin_key: cfg.hotkey.pin_key,
            pin_modifiers: cfg.hotkey.pin_modifiers,
            recapture_key: cfg.hotkey.recapture_key,
            recapture_modifiers: cfg.hotkey.recapture_modifiers,
            double_click: cfg.double_click_action,
            ocr_after_copy: crate::settings::OcrAfterCopy::Close,
            beautify_enabled: false,
            window_snap: false,
            control_snap: false,
            colors: cfg.swatch_colors,
            color_index: cfg.color_index,
            line_style: cfg.line_style,
            arrow_style: cfg.arrow_style,
            glow_opacity: cfg.glow_opacity,
            badge_mark: cfg.badge_mark,
            save: crate::settings::SavePrefs::default(),
            ui_scale: crate::settings::UiScale::P100,
            shot_history: crate::output::history::SessionHistory::new(0),
            pin_edit: None,
            pick_record: false,
            agent_pick: None,
            protected_windows: Vec::new(),
        };
        let mut ov = super::super::Overlay::new(
            crate::capture::CapturedScreen {
                width: w,
                height: h,
                origin_x: 0,
                origin_y: 0,
                rgba,
            },
            opts,
        )
        .expect("测试用 Overlay 初始化应成功");
        ov.show_cursor = false;
        ov.first_paint = false;
        ov
    }

    /// 端到端回归：自由套索 / 多边形 / 多窗口在放大镜可见时闭合，绝不可被 `hide_magnifier -> draw_region` 清空掩码变回矩形；
    /// 闭合后覆盖层画面仅轮廓内部保持原图全亮、外接矩形空白角落保持暗化，导出图轮廓外严格全透明，且不会因双击起点误退出。
    #[test]
    fn closing_lasso_polygon_and_multiwindow_preserves_mask_with_active_magnifier() {
        let orig_rgb = [220u8, 200, 180, 255];

        // 1) 自由套索（三角形轨迹，右上/左下在包围盒内但在三角形外）
        let mut lasso = test_overlay(400, 320, orig_rgb);
        let dim_px = px(&lasso.dimmed, 10, 10);
        lasso.set_capture_mode(CaptureMode::Freehand);
        lasso.magnifier.rect = Some(SelRect {
            x: 10,
            y: 10,
            w: 110,
            h: 110,
        });
        lasso.on_lbutton_down(60, 60);
        lasso.on_mouse_move(260, 60);
        lasso.on_mouse_move(160, 220);
        lasso.on_lbutton_up();

        let sel = lasso.selection.expect("自由套索闭合后应生成外接选区");
        assert!(lasso.irregular_mask.is_some(), "自由套索闭合后不得丢失不规则掩码");
        assert!(lasso.magnifier.rect.is_none(), "闭合后放大镜应收起");
        assert!(!lasso.down_started_draw, "闭合不得置位双击直接退出标记");
        assert_eq!(px(&lasso.display, 160, 100), orig_rgb, "套索内部应全亮");
        assert_eq!(px(&lasso.display, 72, 208), dim_px, "套索外接矩形内但轮廓外应保持暗化");
        let baked = lasso.baked_selection(sel).expect("应能烘焙套索选区");
        assert_eq!(px(&baked, 100, 40), orig_rgb, "导出图套索内部应不透明");
        assert_eq!(px(&baked, 12, 148), [0, 0, 0, 0], "导出图轮廓外角落必须全透明");

        // 2) 多边形点选（点击起点闭合 + 紧跟双击起点不应误触发复制关闭）
        let mut poly = test_overlay(400, 320, orig_rgb);
        let dim_poly = px(&poly.dimmed, 10, 10);
        poly.set_capture_mode(CaptureMode::Polygon);
        poly.magnifier.rect = Some(SelRect {
            x: 12,
            y: 12,
            w: 110,
            h: 110,
        });
        poly.on_lbutton_down(80, 60);
        poly.on_lbutton_up();
        poly.on_lbutton_down(280, 60);
        poly.on_lbutton_up();
        poly.on_lbutton_down(180, 220);
        poly.on_lbutton_up();
        poly.on_lbutton_down(82, 62); // 落入起点吸附半径闭合
        assert!(poly.selection.is_some());
        assert!(poly.irregular_mask.is_some(), "多边形闭合后不得丢失不规则掩码");
        assert!(!poly.down_started_draw);
        // 模拟用户习惯性双击起点闭合：此时不得把 cancelled 置 false（即未误触发 finish_output）
        poly.on_lbutton_dblclick(82, 62);
        assert!(poly.cancelled, "闭合当下的双击不得误触发直接复制并退出覆盖层");
        assert_eq!(px(&poly.display, 180, 100), orig_rgb, "多边形内部应全亮");
        assert_eq!(px(&poly.display, 92, 208), dim_poly, "多边形外部角落应保持暗化");
        let poly_sel = poly.selection.unwrap();
        let poly_baked = poly.baked_selection(poly_sel).expect("应能烘焙多边形选区");
        assert_eq!(px(&poly_baked, 100, 40), orig_rgb);
        assert_eq!(px(&poly_baked, 12, 148), [0, 0, 0, 0]);

        // 3) 多窗口组合确认：两窗口之间空隙必须保持暗化与透明
        let mut multi = test_overlay(400, 320, orig_rgb);
        let dim_multi = px(&multi.dimmed, 10, 10);
        multi.set_capture_mode(CaptureMode::MultiWindow);
        multi.magnifier.rect = Some(SelRect {
            x: 10,
            y: 10,
            w: 110,
            h: 110,
        });
        multi.multi_windows.push((
            1,
            SelRect {
                x: 40,
                y: 50,
                w: 80,
                h: 90,
            },
        ));
        multi.multi_windows.push((
            2,
            SelRect {
                x: 200,
                y: 70,
                w: 90,
                h: 100,
            },
        ));
        multi.commit_multi_windows();
        let msel = multi.selection.expect("多窗口确认后应生成并集选区");
        assert!(multi.irregular_mask.is_some(), "多窗口确认后不得丢失掩码");
        assert_eq!(px(&multi.display, 70, 90), orig_rgb, "窗口 1 内部应全亮");
        assert_eq!(px(&multi.display, 240, 110), orig_rgb, "窗口 2 内部应全亮");
        assert_eq!(
            px(&multi.display, 160, 100),
            dim_multi,
            "两窗口间隙在覆盖层上应保持暗化"
        );
        let multi_baked = multi.baked_selection(msel).expect("应能烘焙多窗口选区");
        assert_eq!(px(&multi_baked, 120, 50), [0, 0, 0, 0], "两窗口间隙导出必须全透明");

        // 4) 再次截图（Ctrl+Shift+1）应彻底清理不规则掩码并复位到矩形模式
        multi.on_recapture();
        assert!(multi.selection.is_none());
        assert!(multi.irregular_mask.is_none());
        assert_eq!(multi.capture_mode, CaptureMode::Rect);
    }

    /// 视觉验收：`cargo test irregular_confirmed_overlay_visual_dump -- --ignored --nocapture`
    /// 输出浅色与深色两张 PNG 至 `%TEMP%\loupe-visual-qa\irregular_confirmed_{light,dark}.png`，
    /// 展示真实覆盖层闭合后的效果：轮廓外暗化、轮廓内全亮、2px 陶土轮廓线 + 克制中性外接参考虚线与微缩手柄。
    #[test]
    #[ignore]
    fn irregular_confirmed_overlay_visual_dump() {
        let dir = std::env::var_os("LOUPE_QA_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("loupe-visual-qa"));
        std::fs::create_dir_all(&dir).expect("创建 visual QA 目录失败");

        for (tag, pal, dark) in [
            ("light", &crate::theme::LIGHT, false),
            ("dark", &crate::theme::DARK, true),
        ] {
            let (w, h) = (960u32, 620u32);
            let mut screen = Pixmap::new(w, h).unwrap();
            let ui = Ui::from_dpi(144);
            // 绘制有层次的模拟桌面，直观检验闭合多边形内外亮度与对比度
            for y in 0..h {
                for x in 0..w {
                    let tx = x as f32 / w as f32;
                    let ty = y as f32 / h as f32;
                    let col = if dark {
                        [
                            (34.0 + 26.0 * tx) as u8,
                            (38.0 + 22.0 * ty) as u8,
                            (44.0 + 30.0 * (1.0 - tx)) as u8,
                            255,
                        ]
                    } else {
                        [
                            (244.0 - 24.0 * tx) as u8,
                            (236.0 - 20.0 * ty) as u8,
                            (224.0 + 18.0 * ty) as u8,
                            255,
                        ]
                    };
                    let o = ((y * w + x) * 4) as usize;
                    screen.data_mut()[o..o + 4].copy_from_slice(&col);
                }
            }
            draw_mock_window(
                &mut screen,
                SelRect {
                    x: 90,
                    y: 70,
                    w: 420,
                    h: 340,
                },
                "Loupe v0.20.2 - Polygon Capture",
                dark,
                pal.accent_soft,
                ui,
            );
            draw_mock_window(
                &mut screen,
                SelRect {
                    x: 470,
                    y: 160,
                    w: 390,
                    h: 340,
                },
                "Preview Canvas",
                dark,
                pal.success_soft,
                ui,
            );

            let mut ov = test_overlay(w, h, [0, 0, 0, 255]);
            ov.palette = pal;
            ov.ui = ui;
            ov.original = screen.clone();
            ov.dimmed = screen;
            super::super::surface::dim_pixmap(&mut ov.dimmed, super::super::surface::dim_k());
            ov.display = ov.dimmed.clone();
            ov.set_capture_mode(CaptureMode::Polygon);
            ov.magnifier.rect = Some(SelRect {
                x: 20,
                y: 20,
                w: 120,
                h: 120,
            });
            for (px, py) in [
                (170, 120),
                (520, 95),
                (760, 220),
                (670, 445),
                (440, 390),
                (230, 455),
                (145, 290),
            ] {
                ov.on_lbutton_down(px, py);
                ov.on_lbutton_up();
            }
            ov.on_lbutton_down(172, 122); // 点击起点闭合
            let _ = ov.draw_region(SelRect {
                x: 0,
                y: 0,
                w: w as i32,
                h: h as i32,
            });

            let out = dir.join(format!("irregular_confirmed_{tag}.png"));
            crate::output::save_png(&ov.display, &out).expect("保存 visual QA PNG 失败");
            println!("saved {}", out.display());
        }
    }
}
