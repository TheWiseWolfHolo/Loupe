// SPDX-License-Identifier: GPL-3.0-only
//! 描边类基础图形渲染：直线、椭圆、手绘自由笔画。
//! 从 `render::mod` 拆出，控制单文件规模；共同点是都用 `Stroke` 描边（椭圆可填充）。

use tiny_skia::{FillRule, LineCap, LineJoin, PathBuilder, Pixmap, Rect, Transform};

use super::{box_span, paint_of, stroke_of};
use crate::editor::{Point, Style};

/// 直线 / 波浪线：无箭头的纯线段，端点用圆端帽；`wavy` 开启时沿线段绘制平滑正弦波。
pub(super) fn draw_line(pixmap: &mut Pixmap, from: Point, to: Point, wavy: bool, style: &Style, tr: Transform) {
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    let len = dx.hypot(dy);
    if len < 0.5 {
        return;
    }
    let path = if wavy {
        let (ux, uy) = (dx / len, dy / len);
        let (nx, ny) = (-uy, ux);
        let wavelength = (style.width * 4.5).clamp(14.0, 32.0);
        let amp = (style.width * 1.15).clamp(3.0, 10.0);
        let taper = (wavelength * 0.25).min(len * 0.15).max(1.0);
        let steps = (len / 2.0).ceil().clamp(8.0, 1200.0) as usize;
        let mut pb = PathBuilder::new();
        pb.move_to(from.x, from.y);
        for i in 1..=steps {
            let s = len * (i as f32 / steps as f32);
            let env = (s / taper).min((len - s) / taper).clamp(0.0, 1.0);
            let off = amp * env * (std::f32::consts::TAU * s / wavelength).sin();
            pb.line_to(from.x + ux * s + nx * off, from.y + uy * s + ny * off);
        }
        let Some(p) = pb.finish() else { return };
        p
    } else {
        let mut pb = PathBuilder::new();
        pb.move_to(from.x, from.y);
        pb.line_to(to.x, to.y);
        let Some(p) = pb.finish() else { return };
        p
    };
    if style.is_gradient() {
        super::gradient_stroke::stroke_gradient(pixmap, &path, style, tr);
        return;
    }
    let paint = paint_of(style, from, to);
    let stroke = stroke_of(style, LineCap::Round, LineJoin::Round);
    pixmap.stroke_path(&path, &paint, &stroke, tr, None);
}

/// 连续多顶点折线：`arrow` 为真时在末端沿最后一段切线绘制实心三角箭头。
pub(super) fn draw_polyline(pixmap: &mut Pixmap, pts: &[Point], arrow: bool, style: &Style, tr: Transform) {
    if pts.len() < 2 {
        return;
    }
    let last_tip = *pts.last().unwrap();
    // 找最后一段有效方向（跳过末端重合点）
    let tail_dir = pts.iter().rev().skip(1).find_map(|p| {
        let dx = last_tip.x - p.x;
        let dy = last_tip.y - p.y;
        let len = dx.hypot(dy);
        (len >= 0.5).then_some((dx / len, dy / len, len))
    });

    let mut draw_pts = pts.to_vec();
    let head_info = if arrow && let Some((ux, uy, seg_len)) = tail_dir {
        let head = crate::editor::arrow_head_len(style.width).min(seg_len * 0.95);
        let retract = (head * 0.65).min(seg_len * 0.8);
        if let Some(end) = draw_pts.last_mut() {
            *end = Point::new(last_tip.x - ux * retract, last_tip.y - uy * retract);
        }
        Some((ux, uy, head))
    } else {
        None
    };

    let mut pb = PathBuilder::new();
    pb.move_to(draw_pts[0].x, draw_pts[0].y);
    let mut has_seg = false;
    for w in draw_pts.windows(2) {
        if (w[1].x - w[0].x).hypot(w[1].y - w[0].y) >= 0.25 {
            pb.line_to(w[1].x, w[1].y);
            has_seg = true;
        }
    }
    let (ga, gb) = points_bounds(pts);
    let (ga, gb) = box_span(ga.x, ga.y, gb.x, gb.y);
    let paint = paint_of(style, ga, gb);
    if has_seg && let Some(path) = pb.finish() {
        if style.is_gradient() {
            super::gradient_stroke::stroke_gradient(pixmap, &path, style, tr);
        } else {
            let stroke = stroke_of(style, LineCap::Round, LineJoin::Round);
            pixmap.stroke_path(&path, &paint, &stroke, tr, None);
        }
    }
    if let Some((ux, uy, head)) = head_info {
        let half = head * 0.45;
        let base = Point::new(last_tip.x - ux * head, last_tip.y - uy * head);
        let (px, py) = (-uy, ux);
        let mut tri = PathBuilder::new();
        tri.move_to(last_tip.x, last_tip.y);
        tri.line_to(base.x + px * half, base.y + py * half);
        tri.line_to(base.x - px * half, base.y - py * half);
        tri.close();
        if let Some(p) = tri.finish() {
            pixmap.fill_path(&p, &paint, FillRule::Winding, tr, None);
        }
    }
}

/// 折线包围盒：渐变方向用它（折返的手绘不让渐变跟着倒退）。
fn points_bounds(pts: &[Point]) -> (Point, Point) {
    let first = pts[0];
    let (mut x0, mut y0, mut x1, mut y1) = (first.x, first.y, first.x, first.y);
    for p in pts {
        (x0, y0) = (x0.min(p.x), y0.min(p.y));
        (x1, y1) = (x1.max(p.x), y1.max(p.y));
    }
    (Point::new(x0, y0), Point::new(x1, y1))
}

/// 椭圆：外接矩形对角两点，`filled` 时填充（半透明由颜色 alpha 表达，与矩形一致）。
pub(super) fn draw_ellipse(pixmap: &mut Pixmap, a: Point, b: Point, filled: bool, style: &Style, tr: Transform) {
    let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
    let (x1, y1) = (a.x.max(b.x), a.y.max(b.y));
    if x1 - x0 < 1.0 || y1 - y0 < 1.0 {
        return;
    }
    let Some(rect) = Rect::from_ltrb(x0, y0, x1, y1) else {
        return;
    };
    let mut pb = PathBuilder::new();
    pb.push_oval(rect);
    let Some(path) = pb.finish() else {
        return;
    };
    let (ga, gb) = box_span(x0, y0, x1, y1);
    let paint = paint_of(style, ga, gb);
    if filled {
        pixmap.fill_path(&path, &paint, FillRule::Winding, tr, None);
        return;
    }
    // 渐变描边沿周长弧长走色（否则水平渐变下上下两边同色）
    if style.is_gradient() {
        super::gradient_stroke::stroke_gradient(pixmap, &path, style, tr);
        return;
    }
    let stroke = stroke_of(style, LineCap::Butt, LineJoin::Miter);
    pixmap.stroke_path(&path, &paint, &stroke, tr, None);
}

/// 手绘：用「相邻点中点 + 二次贝塞尔」平滑折线。
/// 从首点出发，每对相邻点的中点用二次贝塞尔连接（控制点取原始点），
/// 只在相邻点有实际距离时绘制，避免重合点产生退化线段。
pub(super) fn draw_freehand(pixmap: &mut Pixmap, pts: &[Point], style: &Style, tr: Transform) {
    if pts.len() < 2 {
        return;
    }
    let mut pb = PathBuilder::new();
    pb.move_to(pts[0].x, pts[0].y);
    let mut emitted = false;
    for i in 1..pts.len() {
        let (p0, p1) = (pts[i - 1], pts[i]);
        let (dx, dy) = (p1.x - p0.x, p1.y - p0.y);
        if dx * dx + dy * dy < 0.25 {
            continue;
        }
        let (mx, my) = ((p0.x + p1.x) * 0.5, (p0.y + p1.y) * 0.5);
        if !emitted {
            // 第一段：从中点开始直线到首个中点（保留首点端点）
            pb.line_to(mx, my);
            emitted = true;
        } else {
            pb.quad_to(p0.x, p0.y, mx, my);
        }
    }
    if !emitted {
        return;
    }
    let last = pts[pts.len() - 1];
    pb.line_to(last.x, last.y);
    let Some(path) = pb.finish() else {
        return;
    };
    let (ga, gb) = points_bounds(pts);
    let (ga, gb) = box_span(ga.x, ga.y, gb.x, gb.y);
    let paint = paint_of(style, ga, gb);
    // 手绘是开路径：沿笔迹弧长走色（与矩形 / 椭圆一致）
    if style.is_gradient() {
        super::gradient_stroke::stroke_gradient(pixmap, &path, style, tr);
        return;
    }
    let stroke = stroke_of(style, LineCap::Round, LineJoin::Round);
    pixmap.stroke_path(&path, &paint, &stroke, tr, None);
}
