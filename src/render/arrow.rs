// SPDX-License-Identifier: GPL-3.0-only
//! 箭头渲染（PixPin 多样式箭头）：
//! 支持 5 种外观：经典实心 / 锥形镖头 / 开口折线 / 空心三角 / 双向箭头，
//! 均沿三次贝塞尔曲线渲染，兼容纯色、渐变与虚线线型。

use crate::editor::{
    ArrowStyle, Point, Style, arrow_head_len, end_tangent, flatten, head_entry_t, polyline_len, split_left,
    split_subcurve, start_tangent, t_at_arc_from_end,
};
use tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform};

use super::{paint_of, stroke_of};

/// 绘制箭头（直线或三次贝塞尔曲线），按 `style.arrow` 分派五种视觉形态。
pub(super) fn draw_arrow(
    pixmap: &mut Pixmap,
    from: Point,
    c1: Point,
    c2: Point,
    to: Point,
    style: &Style,
    tr: Transform,
) {
    let pts = flatten(from, c1, c2, to);
    let total = polyline_len(&pts);
    if total < 0.5 {
        return;
    }
    let paint = paint_of(style, from, to);
    match style.arrow {
        ArrowStyle::Solid => draw_solid(pixmap, from, c1, c2, to, &pts, total, style, &paint, tr),
        ArrowStyle::Tapered => draw_tapered(pixmap, from, c1, c2, to, &pts, total, style, &paint, tr),
        ArrowStyle::Open => draw_open(pixmap, from, c1, c2, to, &pts, total, style, &paint, tr),
        ArrowStyle::Hollow => draw_hollow(pixmap, from, c1, c2, to, &pts, total, style, &paint, tr),
        ArrowStyle::Double => draw_double(pixmap, from, c1, c2, to, &pts, total, style, &paint, tr),
    }
}

/// 1) 经典实心三角箭头（保留既有曲线截断与深插防缝逻辑）。
#[allow(clippy::too_many_arguments)]
fn draw_solid(
    pixmap: &mut Pixmap,
    from: Point,
    c1: Point,
    c2: Point,
    to: Point,
    pts: &[Point],
    total: f32,
    style: &Style,
    paint: &Paint<'_>,
    tr: Transform,
) {
    let (ux, uy) = end_unit_dir(c1, c2, to, pts);
    let head = arrow_head_len(style.width).min(total);
    let half = head * 0.45;
    let base = Point::new(to.x - ux * head, to.y - uy * head);

    let t0 = head_entry_t(from, c1, c2, to, base, (ux, uy), head, half).unwrap_or_else(|| t_at_arc_from_end(pts, head));
    let seg = split_left(from, c1, c2, to, t0);
    let (tx, ty) = seg_end_tangent(seg, (ux, uy));
    let deep = (style.width * 0.5 + 1.0).max(1.0);
    let line_end = Point::new(seg[3].x + tx * deep, seg[3].y + ty * deep);
    stroke_cubic(pixmap, from, seg[1], seg[2], line_end, style, paint, tr);
    fill_triangle_head(pixmap, to, (ux, uy), head, half, paint, tr);
}

/// 锥形镖头。
///
/// 实线时绘出从细圆尾渐粗至脖颈的平滑锥形多边形杆身 + 微凹燕尾镖头；
/// 虚线 / 点划线时保持虚线杆身 + 燕尾镖头，避免样式冲突。
#[allow(clippy::too_many_arguments)]
fn draw_tapered(
    pixmap: &mut Pixmap,
    from: Point,
    c1: Point,
    c2: Point,
    to: Point,
    pts: &[Point],
    total: f32,
    style: &Style,
    paint: &Paint<'_>,
    tr: Transform,
) {
    let (ux, uy) = end_unit_dir(c1, c2, to, pts);
    let head = (arrow_head_len(style.width) * 1.12).min(total);
    let half = head * 0.48;
    let notch = head * 0.78;
    let notch_pt = Point::new(to.x - ux * notch, to.y - uy * notch);
    let barb_base = Point::new(to.x - ux * head, to.y - uy * head);

    let t0 = head_entry_t(from, c1, c2, to, barb_base, (ux, uy), head, half)
        .unwrap_or_else(|| t_at_arc_from_end(pts, notch));

    if !style.line.is_solid() {
        let seg = split_left(from, c1, c2, to, t0);
        let (tx, ty) = seg_end_tangent(seg, (ux, uy));
        let deep = (style.width * 0.4 + 1.0).max(1.0);
        let line_end = Point::new(seg[3].x + tx * deep, seg[3].y + ty * deep);
        stroke_cubic(pixmap, from, seg[1], seg[2], line_end, style, paint, tr);
    } else if t0 > 1e-3 {
        let seg = split_left(from, c1, c2, to, t0);
        let (tx, ty) = seg_end_tangent(seg, (ux, uy));
        let overlap = (head * 0.18).max(1.5);
        let end_pt = Point::new(seg[3].x + tx * overlap, seg[3].y + ty * overlap);
        let shaft = flatten(seg[0], seg[1], seg[2], end_pt);
        let r_start = (style.width * 0.18).max(0.75);
        let r_end = (style.width * 0.62).max(1.8);
        fill_tapered_ribbon(pixmap, &shaft, r_start, r_end, paint, tr);
    }

    // 微凹燕尾镖头（4 点闭合路径）
    let (px, py) = (-uy, ux);
    let mut pb = PathBuilder::new();
    pb.move_to(to.x, to.y);
    pb.line_to(barb_base.x + px * half, barb_base.y + py * half);
    pb.line_to(notch_pt.x, notch_pt.y);
    pb.line_to(barb_base.x - px * half, barb_base.y - py * half);
    pb.close();
    if let Some(path) = pb.finish() {
        pixmap.fill_path(&path, paint, FillRule::Winding, tr, None);
    }
}

/// 3) 开口折线箭头：完整圆头线身 + 两条干净的 V 形开口侧翼（侧翼始终实线圆角）。
#[allow(clippy::too_many_arguments)]
fn draw_open(
    pixmap: &mut Pixmap,
    from: Point,
    c1: Point,
    c2: Point,
    to: Point,
    pts: &[Point],
    total: f32,
    style: &Style,
    paint: &Paint<'_>,
    tr: Transform,
) {
    let (ux, uy) = end_unit_dir(c1, c2, to, pts);
    let head = (arrow_head_len(style.width) * 0.95).min(total);
    let half = head * 0.56;
    let wing_base = Point::new(to.x - ux * head, to.y - uy * head);

    // 线身略微缩进尖端半个线宽以内，避免平头或圆头冲出 V 形折角尖
    let retract = (style.width * 0.35).min(total * 0.4);
    let t_end = t_at_arc_from_end(pts, retract);
    let seg = split_left(from, c1, c2, to, t_end);
    let mut line = PathBuilder::new();
    line.move_to(seg[0].x, seg[0].y);
    line.cubic_to(seg[1].x, seg[1].y, seg[2].x, seg[2].y, seg[3].x, seg[3].y);
    if let Some(path) = line.finish() {
        let stroke = stroke_of(style, LineCap::Round, LineJoin::Round);
        pixmap.stroke_path(&path, paint, &stroke, tr, None);
    }

    let (px, py) = (-uy, ux);
    let left_wing = Point::new(wing_base.x + px * half, wing_base.y + py * half);
    let right_wing = Point::new(wing_base.x - px * half, wing_base.y - py * half);
    let mut chevron = PathBuilder::new();
    chevron.move_to(left_wing.x, left_wing.y);
    chevron.line_to(to.x, to.y);
    chevron.line_to(right_wing.x, right_wing.y);
    if let Some(path) = chevron.finish() {
        let head_stroke = Stroke {
            width: style.width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        pixmap.stroke_path(&path, paint, &head_stroke, tr, None);
    }
}

/// 4) 空心三角箭头：杆身干净停在底边外侧，三角轮廓以实线描边、内部留白透底。
#[allow(clippy::too_many_arguments)]
fn draw_hollow(
    pixmap: &mut Pixmap,
    from: Point,
    c1: Point,
    c2: Point,
    to: Point,
    pts: &[Point],
    total: f32,
    style: &Style,
    paint: &Paint<'_>,
    tr: Transform,
) {
    let (ux, uy) = end_unit_dir(c1, c2, to, pts);
    let head = (arrow_head_len(style.width) * 1.1).min(total);
    let half = head * 0.50;
    let base = Point::new(to.x - ux * head, to.y - uy * head);

    let t0 = head_entry_t(from, c1, c2, to, base, (ux, uy), head, half).unwrap_or_else(|| t_at_arc_from_end(pts, head));
    if t0 > 1e-3 {
        let seg = split_left(from, c1, c2, to, t0);
        stroke_cubic(pixmap, seg[0], seg[1], seg[2], seg[3], style, paint, tr);
    }

    let (px, py) = (-uy, ux);
    let mut tri = PathBuilder::new();
    tri.move_to(to.x, to.y);
    tri.line_to(base.x + px * half, base.y + py * half);
    tri.line_to(base.x - px * half, base.y - py * half);
    tri.close();
    if let Some(path) = tri.finish() {
        let stroke = Stroke {
            width: (style.width * 0.85).clamp(1.5, 8.0),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        pixmap.stroke_path(&path, paint, &stroke, tr, None);
    }
}

/// 5) 双向箭头：两端沿各自切线绘制实心三角头，中间杆身在两端头边界处裁切。
#[allow(clippy::too_many_arguments)]
fn draw_double(
    pixmap: &mut Pixmap,
    from: Point,
    c1: Point,
    c2: Point,
    to: Point,
    pts: &[Point],
    total: f32,
    style: &Style,
    paint: &Paint<'_>,
    tr: Transform,
) {
    let (ux, uy) = end_unit_dir(c1, c2, to, pts);
    let (sx, sy) = start_unit_dir(from, c1, c2, pts);
    let head = arrow_head_len(style.width).min(total * 0.48);
    let half = head * 0.45;

    let end_base = Point::new(to.x - ux * head, to.y - uy * head);
    let start_base = Point::new(from.x - sx * head, from.y - sy * head);

    let t_end =
        head_entry_t(from, c1, c2, to, end_base, (ux, uy), head, half).unwrap_or_else(|| t_at_arc_from_end(pts, head));
    // 反向求起点处的头部截断参数
    let rev_pts: Vec<Point> = pts.iter().copied().rev().collect();
    let t_start_rev = head_entry_t(to, c2, c1, from, start_base, (sx, sy), head, half)
        .unwrap_or_else(|| t_at_arc_from_end(&rev_pts, head));
    let t_start = (1.0 - t_start_rev).clamp(0.0, 1.0);

    if t_end > t_start + 1e-3 {
        let sub = split_subcurve(from, c1, c2, to, t_start, t_end);
        let deep = (style.width * 0.5 + 1.0).max(1.0);
        let (tx1, ty1) = seg_end_tangent(sub, (ux, uy));
        let (tx0, ty0) = seg_start_tangent(sub, (sx, sy));
        let start_ext = Point::new(sub[0].x + tx0 * deep, sub[0].y + ty0 * deep);
        let end_ext = Point::new(sub[3].x + tx1 * deep, sub[3].y + ty1 * deep);
        stroke_cubic(pixmap, start_ext, sub[1], sub[2], end_ext, style, paint, tr);
    }

    fill_triangle_head(pixmap, to, (ux, uy), head, half, paint, tr);
    fill_triangle_head(pixmap, from, (sx, sy), head, half, paint, tr);
}

#[allow(clippy::too_many_arguments)]
fn stroke_cubic(
    pixmap: &mut Pixmap,
    p0: Point,
    c1: Point,
    c2: Point,
    p3: Point,
    style: &Style,
    paint: &Paint<'_>,
    tr: Transform,
) {
    let mut line = PathBuilder::new();
    line.move_to(p0.x, p0.y);
    line.cubic_to(c1.x, c1.y, c2.x, c2.y, p3.x, p3.y);
    if let Some(path) = line.finish() {
        let stroke = stroke_of(style, LineCap::Butt, LineJoin::Miter);
        pixmap.stroke_path(&path, paint, &stroke, tr, None);
    }
}

fn fill_triangle_head(
    pixmap: &mut Pixmap,
    tip: Point,
    (ux, uy): (f32, f32),
    head: f32,
    half: f32,
    paint: &Paint<'_>,
    tr: Transform,
) {
    let base = Point::new(tip.x - ux * head, tip.y - uy * head);
    let (px, py) = (-uy, ux);
    let mut tri = PathBuilder::new();
    tri.move_to(tip.x, tip.y);
    tri.line_to(base.x + px * half, base.y + py * half);
    tri.line_to(base.x - px * half, base.y - py * half);
    tri.close();
    if let Some(path) = tri.finish() {
        pixmap.fill_path(&path, paint, FillRule::Winding, tr, None);
    }
}

/// 沿折线生成从 `r_start` 平滑渐粗至 `r_end` 的多边形带，尾部补圆弧。
fn fill_tapered_ribbon(pixmap: &mut Pixmap, pts: &[Point], r_start: f32, r_end: f32, paint: &Paint<'_>, tr: Transform) {
    if pts.len() < 2 {
        return;
    }
    let n = pts.len();
    let mut left = Vec::with_capacity(n);
    let mut right = Vec::with_capacity(n);
    for (i, p) in pts.iter().enumerate() {
        let (dx, dy) = if i == 0 {
            (pts[1].x - pts[0].x, pts[1].y - pts[0].y)
        } else if i + 1 == n {
            (pts[n - 1].x - pts[n - 2].x, pts[n - 1].y - pts[n - 2].y)
        } else {
            (pts[i + 1].x - pts[i - 1].x, pts[i + 1].y - pts[i - 1].y)
        };
        let (ux, uy) = normalize(dx, dy).unwrap_or((1.0, 0.0));
        let (px, py) = (-uy, ux);
        let t = i as f32 / (n - 1) as f32;
        let r = r_start + (r_end - r_start) * t;
        left.push(Point::new(p.x + px * r, p.y + py * r));
        right.push(Point::new(p.x - px * r, p.y - py * r));
    }
    let mut pb = PathBuilder::new();
    pb.move_to(left[0].x, left[0].y);
    for p in &left[1..] {
        pb.line_to(p.x, p.y);
    }
    for p in right.iter().rev() {
        pb.line_to(p.x, p.y);
    }
    pb.close();
    if let Some(path) = pb.finish() {
        pixmap.fill_path(&path, paint, FillRule::Winding, tr, None);
    }
    // 细圆尾端帽
    if let Some(cap) = PathBuilder::from_circle(pts[0].x, pts[0].y, r_start) {
        pixmap.fill_path(&cap, paint, FillRule::Winding, tr, None);
    }
}

fn seg_end_tangent(seg: [Point; 4], fallback: (f32, f32)) -> (f32, f32) {
    normalize(seg[3].x - seg[2].x, seg[3].y - seg[2].y).unwrap_or(fallback)
}

fn seg_start_tangent(seg: [Point; 4], fallback: (f32, f32)) -> (f32, f32) {
    normalize(seg[0].x - seg[1].x, seg[0].y - seg[1].y).unwrap_or(fallback)
}

fn end_unit_dir(c1: Point, c2: Point, to: Point, pts: &[Point]) -> (f32, f32) {
    let t = end_tangent(c1, c2, to);
    if let Some(u) = normalize(t.x, t.y) {
        return u;
    }
    let prev = pts[pts.len() - 2];
    normalize(to.x - prev.x, to.y - prev.y).unwrap_or((1.0, 0.0))
}

fn start_unit_dir(from: Point, c1: Point, c2: Point, pts: &[Point]) -> (f32, f32) {
    let t = start_tangent(from, c1, c2);
    if let Some(u) = normalize(t.x, t.y) {
        return u;
    }
    let next = pts[1];
    normalize(from.x - next.x, from.y - next.y).unwrap_or((-1.0, 0.0))
}

fn normalize(x: f32, y: f32) -> Option<(f32, f32)> {
    let len = (x * x + y * y).sqrt();
    if len < 1e-6 { None } else { Some((x / len, y / len)) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::{Kind, Object};

    fn canvas(w: u32, h: u32) -> Pixmap {
        let mut p = Pixmap::new(w, h).unwrap();
        p.fill(tiny_skia::Color::TRANSPARENT);
        p
    }

    fn alpha_at(p: &Pixmap, x: u32, y: u32) -> u8 {
        p.data()[((y * p.width() + x) * 4 + 3) as usize]
    }

    fn vertical_span(p: &Pixmap, x: u32) -> usize {
        (0..p.height()).filter(|&y| alpha_at(p, x, y) > 32).count()
    }

    #[test]
    fn tapered_arrow_widens_from_tail_to_neck() {
        let mut p = canvas(220, 80);
        let obj = Object {
            kind: Kind::arrow(Point::new(20.0, 40.0), Point::new(200.0, 40.0)),
            style: Style::new([216, 74, 47, 255], 8.0).with_arrow(ArrowStyle::Tapered),
        };
        crate::render::draw_object(&mut p, &obj);

        let tail_w = vertical_span(&p, 26);
        let neck_w = vertical_span(&p, 160);
        assert!(tail_w >= 2, "尾端应有墨：{tail_w}");
        assert!(
            neck_w > tail_w * 2,
            "锥形箭头脖颈应明显宽于尾端：tail={tail_w} neck={neck_w}"
        );
    }

    #[test]
    fn hollow_arrow_keeps_triangle_interior_transparent() {
        let mut p = canvas(220, 80);
        let obj = Object {
            kind: Kind::arrow(Point::new(20.0, 40.0), Point::new(200.0, 40.0)),
            style: Style::new([216, 74, 47, 255], 6.0).with_arrow(ArrowStyle::Hollow),
        };
        crate::render::draw_object(&mut p, &obj);

        // 三角头内部中心（尖端 200，头长 ~26，中心大约在 x=184, y=40）应保持透明
        assert_eq!(alpha_at(&p, 184, 40), 0, "空心三角内部应透明");
        assert!(alpha_at(&p, 80, 40) > 150, "杆身应有像素");
        assert!(vertical_span(&p, 184) >= 4, "空心三角上下斜边应有描边像素");
    }

    #[test]
    fn open_arrow_draws_wings_without_filled_center_behind_tip() {
        let mut p = canvas(220, 80);
        let obj = Object {
            kind: Kind::arrow(Point::new(20.0, 40.0), Point::new(200.0, 40.0)),
            style: Style::new([216, 74, 47, 255], 4.0).with_arrow(ArrowStyle::Open),
        };
        crate::render::draw_object(&mut p, &obj);

        assert!(alpha_at(&p, 100, 40) > 150, "开口箭头线身应有像素");
        // 侧翼延伸到上方和下方
        let upper = (28..38).any(|y| alpha_at(&p, 190, y) > 100);
        let lower = (43..53).any(|y| alpha_at(&p, 190, y) > 100);
        assert!(upper && lower, "开口箭头上下侧翼应均可见");
    }

    #[test]
    fn double_arrow_has_wide_heads_at_both_ends() {
        let mut p = canvas(220, 80);
        let obj = Object {
            kind: Kind::arrow(Point::new(20.0, 40.0), Point::new(200.0, 40.0)),
            style: Style::new([216, 74, 47, 255], 5.0).with_arrow(ArrowStyle::Double),
        };
        crate::render::draw_object(&mut p, &obj);

        let mid_w = vertical_span(&p, 110);
        let left_head = (20..42).map(|x| vertical_span(&p, x)).max().unwrap_or(0);
        let right_head = (178..200).map(|x| vertical_span(&p, x)).max().unwrap_or(0);
        assert!(left_head > mid_w * 2, "起点端应有箭头头：left={left_head} mid={mid_w}");
        assert!(
            right_head > mid_w * 2,
            "终点端应有箭头头：right={right_head} mid={mid_w}"
        );
    }
}
