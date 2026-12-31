// SPDX-License-Identifier: GPL-3.0-only
//! 线型样本：工具栏格子与线型下拉项共用同一段绘制。
//! 与真实标注走同一套 `render::stroke_of`（含 dash），所以样本不会与出图观感分叉。

use tiny_skia::{FillRule, LineCap, LineJoin, PathBuilder, Pixmap, Stroke, Transform};

use crate::editor::{ArrowStyle, LineShape, LineStyle, Style};
use crate::overlay::SelRect;
use crate::overlay::ui::Ui;
use crate::render::{solid_paint, stroke_of};

/// 在矩形内画一段水平线型样本（左右留边、垂直居中）。
/// 线宽固定约 2 个基准像素：样本是「符号」，不跟真实线宽走，否则 20px 粗线在 26px 格子里看不出虚实。
pub(super) fn draw_sample(pixmap: &mut Pixmap, r: SelRect, line: LineStyle, color: [u8; 4], ui: Ui) {
    let margin = ui.px(5.0);
    let (x0, x1) = ((r.x + margin) as f32, (r.x + r.w - margin) as f32);
    if x1 - x0 < 2.0 {
        return;
    }
    let y = r.y as f32 + r.h as f32 / 2.0;
    let mut pb = PathBuilder::new();
    pb.move_to(x0, y);
    pb.line_to(x1, y);
    let Some(path) = pb.finish() else {
        return;
    };
    let style = Style::new(color, ui.f(2.0)).with_line(line);
    let stroke = stroke_of(&style, LineCap::Butt, LineJoin::Miter);
    pixmap.stroke_path(&path, &solid_paint(color), &stroke, Transform::identity(), None);
}

/// 格子右侧的下拉指示箭头（▾）：告诉用户这一格点得开。
/// 线路样本不占这块：工具栏分支传入细过的矩形（见 `toolbar::draw`）。
pub(super) fn draw_chevron(pixmap: &mut Pixmap, r: SelRect, color: [u8; 4], ui: Ui) {
    let cx = r.x as f32 + r.w as f32 - ui.f(6.5);
    let cy = r.y as f32 + r.h as f32 / 2.0;
    let (dx, dy) = (ui.f(2.6), ui.f(1.5));
    let mut pb = PathBuilder::new();
    pb.move_to(cx - dx, cy - dy);
    pb.line_to(cx, cy + dy);
    pb.line_to(cx + dx, cy - dy);
    let Some(path) = pb.finish() else {
        return;
    };
    let stroke = tiny_skia::Stroke {
        width: ui.f(1.4).max(1.0),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    pixmap.stroke_path(&path, &solid_paint(color), &stroke, Transform::identity(), None);
}

/// 格子右下角的下拉指示三角：序号格子不额外加宽，靠这个小三角开形态下拉。
#[allow(dead_code)]
pub(super) fn draw_corner_chevron(pixmap: &mut Pixmap, corner: SelRect, color: [u8; 4], ui: Ui) {
    let cx = corner.x as f32 + corner.w as f32 * 0.5;
    let cy = corner.y as f32 + corner.h as f32 * 0.5 + ui.f(0.5);
    let (dx, dy) = (ui.f(2.2), ui.f(1.3));
    let mut pb = PathBuilder::new();
    pb.move_to(cx - dx, cy - dy);
    pb.line_to(cx, cy + dy);
    pb.line_to(cx + dx, cy - dy);
    let Some(path) = pb.finish() else {
        return;
    };
    let stroke = tiny_skia::Stroke {
        width: ui.f(1.3).max(1.0),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    pixmap.stroke_path(&path, &solid_paint(color), &stroke, Transform::identity(), None);
}

/// 第一行折叠分组按钮右侧附着 `11px` 窄区内的居中向下小箭头（`▾`）。
pub(super) fn draw_split_chevron(pixmap: &mut Pixmap, r: SelRect, color: [u8; 4], ui: Ui) {
    let cx = r.x as f32 + r.w as f32 * 0.5 - ui.f(0.5);
    let cy = r.y as f32 + r.h as f32 * 0.5 + ui.f(0.5);
    let (dx, dy) = (ui.f(2.3), ui.f(1.35));
    let mut pb = PathBuilder::new();
    pb.move_to(cx - dx, cy - dy);
    pb.line_to(cx, cy + dy);
    pb.line_to(cx + dx, cy - dy);
    let Some(path) = pb.finish() else {
        return;
    };
    let stroke = tiny_skia::Stroke {
        width: ui.f(1.35).max(1.0),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    pixmap.stroke_path(&path, &solid_paint(color), &stroke, Transform::identity(), None);
}

/// 在第二行箭头样式格子里绘制 5 种箭头缩略图标（斜向 45° 清晰矢量符号，各 DPI 等比缩放）。
pub(super) fn draw_arrow_style_sample(pixmap: &mut Pixmap, r: SelRect, style: ArrowStyle, color: [u8; 4], ui: Ui) {
    let cx = r.x as f32 + r.w as f32 * 0.5;
    let cy = r.y as f32 + r.h as f32 * 0.5;
    let span = ui.f(6.5);
    let (x0, y0) = (cx - span, cy + span);
    let (x1, y1) = (cx + span, cy - span);
    let paint = solid_paint(color);
    let w = ui.f(1.75).max(1.2);
    let stroke = Stroke {
        width: w,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    let head = ui.f(5.5);
    let (ux, uy) = (std::f32::consts::FRAC_1_SQRT_2, -std::f32::consts::FRAC_1_SQRT_2);
    let (px, py) = (-uy, ux);
    let tri = |tip_x: f32, tip_y: f32, dx: f32, dy: f32, h: f32, half: f32| {
        let bx = tip_x - dx * h;
        let by = tip_y - dy * h;
        let (nx, ny) = (-dy, dx);
        let mut pb = PathBuilder::new();
        pb.move_to(tip_x, tip_y);
        pb.line_to(bx + nx * half, by + ny * half);
        pb.line_to(bx - nx * half, by - ny * half);
        pb.close();
        pb.finish()
    };
    match style {
        ArrowStyle::Solid => {
            let mut pb = PathBuilder::new();
            pb.move_to(x0, y0);
            pb.line_to(x1 - ux * (head * 0.7), y1 - uy * (head * 0.7));
            if let Some(p) = pb.finish() {
                pixmap.stroke_path(&p, &paint, &stroke, Transform::identity(), None);
            }
            if let Some(p) = tri(x1, y1, ux, uy, head, head * 0.55) {
                pixmap.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
            }
        }
        ArrowStyle::Tapered => {
            // 细尾渐宽锥形 + 微凹燕尾镖头
            let bx = x1 - ux * (head * 1.15);
            let by = y1 - uy * (head * 1.15);
            let nx = x1 - ux * (head * 0.8);
            let ny = y1 - uy * (head * 0.8);
            let tail_r = ui.f(0.6);
            let neck_r = ui.f(1.6);
            let mut pb = PathBuilder::new();
            pb.move_to(x0 + px * tail_r, y0 + py * tail_r);
            pb.line_to(nx + px * neck_r, ny + py * neck_r);
            pb.line_to(bx + px * (head * 0.62), by + py * (head * 0.62));
            pb.line_to(x1, y1);
            pb.line_to(bx - px * (head * 0.62), by - py * (head * 0.62));
            pb.line_to(nx - px * neck_r, ny - py * neck_r);
            pb.line_to(x0 - px * tail_r, y0 - py * tail_r);
            pb.close();
            if let Some(p) = pb.finish() {
                pixmap.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
            }
        }
        ArrowStyle::Open => {
            let mut pb = PathBuilder::new();
            pb.move_to(x0, y0);
            pb.line_to(x1 - ux * 0.5, y1 - uy * 0.5);
            if let Some(p) = pb.finish() {
                pixmap.stroke_path(&p, &paint, &stroke, Transform::identity(), None);
            }
            let bx = x1 - ux * head;
            let by = y1 - uy * head;
            let mut wpb = PathBuilder::new();
            wpb.move_to(bx + px * (head * 0.62), by + py * (head * 0.62));
            wpb.line_to(x1, y1);
            wpb.line_to(bx - px * (head * 0.62), by - py * (head * 0.62));
            if let Some(p) = wpb.finish() {
                pixmap.stroke_path(&p, &paint, &stroke, Transform::identity(), None);
            }
        }
        ArrowStyle::Hollow => {
            let bx = x1 - ux * (head * 1.15);
            let by = y1 - uy * (head * 1.15);
            let mut pb = PathBuilder::new();
            pb.move_to(x0, y0);
            pb.line_to(bx, by);
            if let Some(p) = pb.finish() {
                pixmap.stroke_path(&p, &paint, &stroke, Transform::identity(), None);
            }
            if let Some(p) = tri(x1, y1, ux, uy, head * 1.15, head * 0.62) {
                pixmap.stroke_path(&p, &paint, &stroke, Transform::identity(), None);
            }
        }
        ArrowStyle::Double => {
            let h = head * 0.88;
            let mut pb = PathBuilder::new();
            pb.move_to(x0 + ux * (h * 0.65), y0 + uy * (h * 0.65));
            pb.line_to(x1 - ux * (h * 0.65), y1 - uy * (h * 0.65));
            if let Some(p) = pb.finish() {
                pixmap.stroke_path(&p, &paint, &stroke, Transform::identity(), None);
            }
            if let Some(p) = tri(x1, y1, ux, uy, h, h * 0.55) {
                pixmap.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
            }
            if let Some(p) = tri(x0, y0, -ux, -uy, h, h * 0.55) {
                pixmap.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
            }
        }
    }
}

/// 在第二行直线子形态格子里绘制 3 种形态缩略图（直线 / 波浪线 / 折线）。
pub(super) fn draw_line_shape_sample(pixmap: &mut Pixmap, r: SelRect, shape: LineShape, color: [u8; 4], ui: Ui) {
    let cx = r.x as f32 + r.w as f32 * 0.5;
    let cy = r.y as f32 + r.h as f32 * 0.5;
    let span = ui.f(6.5);
    let paint = solid_paint(color);
    let stroke = Stroke {
        width: ui.f(1.75).max(1.2),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    let mut pb = PathBuilder::new();
    match shape {
        LineShape::Straight => {
            pb.move_to(cx - span, cy + span * 0.75);
            pb.line_to(cx + span, cy - span * 0.75);
        }
        LineShape::Wavy => {
            let steps = 16;
            let amp = ui.f(2.6);
            for i in 0..=steps {
                let t = i as f32 / steps as f32;
                let x = (cx - span) + t * span * 2.0;
                let y = cy + (t * std::f32::consts::TAU * 1.5).sin() * amp;
                if i == 0 {
                    pb.move_to(x, y);
                } else {
                    pb.line_to(x, y);
                }
            }
        }
        LineShape::Polyline => {
            pb.move_to(cx - span, cy + span * 0.65);
            pb.line_to(cx - span * 0.25, cy - span * 0.65);
            pb.line_to(cx + span * 0.3, cy + span * 0.45);
            pb.line_to(cx + span, cy - span * 0.55);
        }
    }
    if let Some(p) = pb.finish() {
        pixmap.stroke_path(&p, &paint, &stroke, Transform::identity(), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Ui {
        Ui::from_dpi(96)
    }

    /// 箭头区与样本不重叠：样本线不越过收缩后的右界，箭头区必须有墨。
    #[test]
    fn chevron_sits_right_of_sample() {
        let ui = base();
        let r = SelRect {
            x: 10,
            y: 10,
            w: 52,
            h: 26,
        };
        let sample = SelRect {
            w: r.w - ui.px(9.0),
            ..r
        };
        let mut pm = Pixmap::new(80, 50).unwrap();
        pm.fill(tiny_skia::Color::TRANSPARENT);
        draw_sample(&mut pm, sample, LineStyle::Solid, [255, 0, 0, 255], ui);

        // 样本所在中线：收缩后的右界之外应为空（箭头不画在中线上）
        let y = (r.y + r.h / 2) as u32;
        for x in (sample.x + sample.w) as u32..(r.x + r.w) as u32 {
            assert!(
                pm.pixel(x, y).is_none_or(|p| p.alpha() == 0),
                "样本不应画到箭头区：x={x}"
            );
        }

        // 箭头自身有墨（否则「可点开」的提示就没了）
        draw_chevron(&mut pm, r, [255, 0, 0, 255], ui);
        let mut ink = 0;
        for x in (sample.x + sample.w) as u32..(r.x + r.w) as u32 {
            for y in r.y as u32..(r.y + r.h) as u32 {
                if pm.pixel(x, y).is_some_and(|p| p.alpha() > 0) {
                    ink += 1;
                }
            }
        }
        assert!(ink > 0, "下拉箭头应该画出来");
    }
}
