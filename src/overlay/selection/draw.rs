// SPDX-License-Identifier: GPL-3.0-only
//! 选区装饰绘制：选区边框、PixPin 风格空心圆八向缩放手柄、顶部坐标尺寸信息胶囊与聚光恢复。
//! 尺寸基准为 100% DPI，经 `Ui` 缩放。

use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform};

use super::super::geometry::{SelRect, info_font_size, info_pad_x, info_pill_parts};
use super::super::shape::rounded_rect;
use super::super::surface::blit_region;
use super::super::ui::Ui;
use crate::editor::Point;
use crate::render::glass::{GlassStyle, render_glass_surface};
use crate::render::mask::FRect;
use crate::render::text::{self as dwrite, FontSpec};
use crate::theme::Palette;

/// 徕卡取景器四角 L 形标尺臂长基准值。
const CORNER_ARM_BASE: f32 = 9.5;
/// 边缘微胶囊缩放手柄主轴半长与厚度基准值。
const EDGE_PILL_LEN_BASE: f32 = 11.0;
const EDGE_PILL_THICK_BASE: f32 = 3.2;

/// 聚光区域恢复：直角直接回贴原图；圆角按遮罩混合（圆周外保持暗化）。
/// `rect` 为**完整**聚光矩形（`part` 可能已被脏区裁剪，不能用它算圆角）。
pub(super) fn restore_glow(display: &mut Pixmap, original: &Pixmap, part: SelRect, rect: FRect, corner: f32) {
    let r = crate::render::mask::clamp_radius(rect, corner);
    if r < 0.5 {
        blit_region(display, original, part);
        return;
    }
    let region = (part.x, part.y, part.x + part.w, part.y + part.h);
    let buf = crate::render::mask::copy_region(original, region);
    crate::render::mask::blend_compact(display, &buf, region, rect, r);
}

/// 画选区光学水晶边框（极细暗对比外衬 + 纯白锐利取景线，深浅底图皆一刀切般清晰，零脏色偏）。
pub(super) fn draw_rect(pixmap: &mut Pixmap, sel: SelRect, ui: Ui) {
    let line = ui
        .f(f32::from(crate::settings::tuning::get().shot.border))
        .clamp(1.0, 2.2);
    let Some(rect) = Rect::from_xywh(
        sel.x as f32 + 0.5,
        sel.y as f32 + 0.5,
        (sel.w as f32 - 1.0).max(1.0),
        (sel.h as f32 - 1.0).max(1.0),
    ) else {
        return;
    };
    let mut pb = PathBuilder::new();
    pb.push_rect(rect);
    let Some(path) = pb.finish() else {
        return;
    };
    let mut halo = Paint::default();
    halo.set_color_rgba8(12, 12, 14, 118);
    let halo_stroke = Stroke {
        width: line + ui.f(1.5),
        ..Default::default()
    };
    pixmap.stroke_path(&path, &halo, &halo_stroke, Transform::identity(), None);

    let mut white = Paint::default();
    white.set_color_rgba8(255, 255, 255, 242);
    let stroke = Stroke {
        width: line,
        ..Default::default()
    };
    pixmap.stroke_path(&path, &white, &stroke, Transform::identity(), None);
}

/// 不规则 / 多窗口选区的外接边界参考框（克制中性双衬细虚线，指示八向缩放范围而不抢夺陶土不规则轮廓焦点）。
pub(super) fn draw_masked_bounds_rect(pixmap: &mut Pixmap, sel: SelRect, ui: Ui) {
    let Some(rect) = Rect::from_xywh(
        sel.x as f32 + 0.5,
        sel.y as f32 + 0.5,
        (sel.w as f32 - 1.0).max(1.0),
        (sel.h as f32 - 1.0).max(1.0),
    ) else {
        return;
    };
    let mut pb = PathBuilder::new();
    pb.push_rect(rect);
    let Some(path) = pb.finish() else {
        return;
    };
    let dash = tiny_skia::StrokeDash::new(vec![ui.f(4.0), ui.f(4.0)], 0.0);
    let mut dark = Paint::default();
    dark.set_color_rgba8(20, 20, 19, 72);
    let dark_stroke = Stroke {
        width: ui.f(1.8),
        dash: dash.clone(),
        ..Default::default()
    };
    pixmap.stroke_path(&path, &dark, &dark_stroke, Transform::identity(), None);

    let mut light = Paint::default();
    light.set_color_rgba8(250, 249, 245, 145);
    let light_stroke = Stroke {
        width: ui.f(1.0),
        dash,
        ..Default::default()
    };
    pixmap.stroke_path(&path, &light, &light_stroke, Transform::identity(), None);
}

/// 不规则 / 多窗口选区的克制八向缩放手柄（半径 3.2px，暖象牙填芯 + 中性暖灰细环，保持可拖拽缩放且不压过不规则轮廓）。
pub(super) fn draw_masked_handles(pixmap: &mut Pixmap, sel: SelRect, ui: Ui) {
    let radius = ui.f(3.2);
    let (x0, y0, x1, y1) = (sel.x, sel.y, sel.x + sel.w, sel.y + sel.h);
    let cx = x0 + sel.w / 2;
    let cy = y0 + sel.h / 2;
    let mut fill = Paint::default();
    fill.set_color_rgba8(250, 249, 245, 235);
    fill.anti_alias = true;
    let mut edge = Paint::default();
    edge.set_color_rgba8(116, 112, 106, 230);
    edge.anti_alias = true;
    let stroke = Stroke {
        width: ui.f(1.3),
        ..Default::default()
    };
    for (hx, hy) in [
        (x0, y0),
        (cx, y0),
        (x1, y0),
        (x0, cy),
        (x1, cy),
        (x0, y1),
        (cx, y1),
        (x1, y1),
    ] {
        let mut pb = PathBuilder::new();
        pb.push_circle(hx as f32, hy as f32, radius);
        if let Some(p) = pb.finish() {
            pixmap.fill_path(&p, &fill, FillRule::Winding, Transform::identity(), None);
            pixmap.stroke_path(&p, &edge, &stroke, Transform::identity(), None);
        }
    }
}

/// 徕卡取景器八向手柄：四角精密纯白 L 形标尺 + 四边雕塑水晶微胶囊（附柔和暗对比描边，任何底色皆锐利）。
pub(super) fn draw_handles(pixmap: &mut Pixmap, sel: SelRect, ui: Ui) {
    let x0 = sel.x as f32;
    let y0 = sel.y as f32;
    let x1 = (sel.x + sel.w) as f32;
    let y1 = (sel.y + sel.h) as f32;
    let arm = ui.f(CORNER_ARM_BASE).min((sel.w.min(sel.h) as f32 * 0.34).max(3.0));
    let thick = ui.f(2.4).clamp(2.0, 3.6);

    let mut pb = PathBuilder::new();
    // 左上
    pb.move_to(x0, y0 + arm);
    pb.line_to(x0, y0);
    pb.line_to(x0 + arm, y0);
    // 右上
    pb.move_to(x1 - arm, y0);
    pb.line_to(x1, y0);
    pb.line_to(x1, y0 + arm);
    // 左下
    pb.move_to(x0, y1 - arm);
    pb.line_to(x0, y1);
    pb.line_to(x0 + arm, y1);
    // 右下
    pb.move_to(x1 - arm, y1);
    pb.line_to(x1, y1);
    pb.line_to(x1, y1 - arm);
    if let Some(corners) = pb.finish() {
        let mut halo = Paint::default();
        halo.set_color_rgba8(12, 12, 14, 138);
        halo.anti_alias = true;
        let hs = Stroke {
            width: thick + ui.f(2.0),
            line_cap: tiny_skia::LineCap::Round,
            line_join: tiny_skia::LineJoin::Round,
            ..Default::default()
        };
        pixmap.stroke_path(&corners, &halo, &hs, Transform::identity(), None);

        let mut white = Paint::default();
        white.set_color_rgba8(255, 255, 255, 252);
        white.anti_alias = true;
        let ws = Stroke {
            width: thick,
            line_cap: tiny_skia::LineCap::Round,
            line_join: tiny_skia::LineJoin::Round,
            ..Default::default()
        };
        pixmap.stroke_path(&corners, &white, &ws, Transform::identity(), None);
    }

    // 四边中点微胶囊手柄
    let cx = x0 + sel.w as f32 * 0.5;
    let cy = y0 + sel.h as f32 * 0.5;
    let len_h = ui.f(EDGE_PILL_LEN_BASE).min((sel.w as f32 * 0.30).max(4.0));
    let len_v = ui.f(EDGE_PILL_LEN_BASE).min((sel.h as f32 * 0.30).max(4.0));
    let th = ui.f(EDGE_PILL_THICK_BASE).clamp(2.5, 4.5);
    let pills = [
        (cx - len_h * 0.5, y0 - th * 0.5, len_h, th),
        (cx - len_h * 0.5, y1 - th * 0.5, len_h, th),
        (x0 - th * 0.5, cy - len_v * 0.5, th, len_v),
        (x1 - th * 0.5, cy - len_v * 0.5, th, len_v),
    ];
    for (px, py, pw, ph) in pills {
        let r = SelRect {
            x: px.round() as i32,
            y: py.round() as i32,
            w: pw.round().max(2.0) as i32,
            h: ph.round().max(2.0) as i32,
        };
        let rad = (r.w.min(r.h) as f32) * 0.5;
        rounded_rect(pixmap, r, rad, [255, 255, 255, 250], Some([12, 12, 14, 155]));
    }
}

/// 绘制三分法构图参考线（3×3 网格，仅屏幕显示，不进导出烘焙）。
pub(super) fn draw_rule_of_thirds(pixmap: &mut Pixmap, sel: SelRect, ui: Ui) {
    if sel.w < 12 || sel.h < 12 {
        return;
    }
    let (x0, y0) = (sel.x as f32, sel.y as f32);
    let (x1, y1) = ((sel.x + sel.w) as f32, (sel.y + sel.h) as f32);
    let mut pb = PathBuilder::new();
    for k in [1.0 / 3.0, 2.0 / 3.0] {
        let vx = (x0 + sel.w as f32 * k).round() + 0.5;
        pb.move_to(vx, y0);
        pb.line_to(vx, y1);
        let hy = (y0 + sel.h as f32 * k).round() + 0.5;
        pb.move_to(x0, hy);
        pb.line_to(x1, hy);
    }
    let Some(path) = pb.finish() else { return };
    // 先铺柔和暗影线再叠浅色细线，深浅底图上均清晰不刺眼
    let mut dark = Paint::default();
    dark.set_color_rgba8(20, 20, 19, 86);
    let dark_stroke = Stroke {
        width: ui.f(2.0),
        ..Default::default()
    };
    pixmap.stroke_path(&path, &dark, &dark_stroke, Transform::identity(), None);

    let mut light = Paint::default();
    light.set_color_rgba8(250, 249, 245, 165);
    let light_stroke = Stroke {
        width: ui.f(1.0),
        ..Default::default()
    };
    pixmap.stroke_path(&path, &light, &light_stroke, Transform::identity(), None);
}

/// 选区顶部信息胶囊（PixPin 风格 `{x}, {y}   {w} × {h} px`，支持相对坐标与导出美化圆角标签）。
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_info_pill(
    pixmap: &mut Pixmap,
    r: SelRect,
    sel: SelRect,
    origin: (i32, i32),
    p: &Palette,
    ui: Ui,
    relative: bool,
    beautify_tag: Option<&str>,
) {
    let (raw_coords, dims) = info_pill_parts(sel, origin);
    let coords = if relative {
        "相对 0, 0".to_string()
    } else {
        raw_coords
    };
    let unit = " px";
    let spec = FontSpec::mono_medium(info_font_size(ui));
    let tag_spec = FontSpec::ui(info_font_size(ui));
    let (cw, ch) = dwrite::measure(&coords, &spec);
    let (dw, dh) = dwrite::measure(&dims, &spec);
    let (uw, uh) = dwrite::measure(unit, &spec);
    let gap = ui.f(10.0);
    let pad_x = info_pad_x(ui);
    let tag_metrics = beautify_tag.map(|t| {
        let (tw, th) = dwrite::measure(t, &tag_spec);
        (t, tw, th, tw + ui.f(10.0))
    });
    let tag_extra = tag_metrics.map(|(_, _, _, bw)| gap * 0.8 + bw).unwrap_or(0.0);
    let content_w = cw + gap + dw + uw + tag_extra;
    let pill_w = ((content_w.ceil() as i32) + pad_x * 2).min(r.w).max(1);
    let pill = SelRect {
        x: r.x,
        y: r.y,
        w: pill_w,
        h: r.h,
    };
    let dark = p.bg[0] < 128;
    render_glass_surface(
        pixmap,
        pill,
        (pill.h as f32 * 0.46).min(ui.f(10.0)),
        dark,
        ui.scale(),
        GlassStyle::FloatingBar,
    );

    let th = ch.max(dh).max(uh);
    let mut x = pill.x as f32 + (pill.w as f32 - content_w).max(0.0) * 0.5;
    let y = pill.y as f32 + (pill.h as f32 - th) * 0.5;
    dwrite::draw(
        pixmap,
        Point::new(x, y),
        &coords,
        &spec,
        p.text_dim,
        Transform::identity(),
    );
    x += cw + gap;
    dwrite::draw(pixmap, Point::new(x, y), &dims, &spec, p.text, Transform::identity());
    x += dw;
    dwrite::draw(pixmap, Point::new(x, y), unit, &spec, p.text_dim, Transform::identity());
    if let Some((tag, tw, t_h, bw)) = tag_metrics {
        x += uw + gap * 0.8;
        let tag_r = SelRect {
            x: x.round() as i32,
            y: pill.y + ui.px(3.0),
            w: bw.ceil() as i32,
            h: (pill.h - ui.px(6.0)).max(1),
        };
        rounded_rect(pixmap, tag_r, ui.f(4.5), p.accent_soft, None);
        let tx = tag_r.x as f32 + (tag_r.w as f32 - tw) * 0.5;
        let ty = tag_r.y as f32 + (tag_r.h as f32 - t_h) * 0.5;
        dwrite::draw(
            pixmap,
            Point::new(tx, ty),
            tag,
            &tag_spec,
            p.accent_text,
            Transform::identity(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_of_thirds_paints_grid_lines_inside_selection() {
        let mut pm = Pixmap::new(120, 90).unwrap();
        pm.fill(tiny_skia::Color::TRANSPARENT);
        let sel = SelRect {
            x: 0,
            y: 0,
            w: 120,
            h: 90,
        };
        draw_rule_of_thirds(&mut pm, sel, Ui::from_dpi(96));
        assert!(pm.pixel(40, 15).unwrap().alpha() > 0, "1/3 竖线应有像素");
        assert!(pm.pixel(80, 15).unwrap().alpha() > 0, "2/3 竖线应有像素");
        assert!(pm.pixel(15, 30).unwrap().alpha() > 0, "1/3 横线应有像素");
        assert!(pm.pixel(15, 60).unwrap().alpha() > 0, "2/3 横线应有像素");
        assert_eq!(pm.pixel(10, 10).unwrap().alpha(), 0, "网格线外应透明");
    }
}
