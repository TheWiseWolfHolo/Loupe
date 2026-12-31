// SPDX-License-Identifier: GPL-3.0-only
//! 工具栏小部件绘制：文字标签、截断、竖分隔线、三层柔影胶囊、一体成型向上尖角气泡、
//! 圆形色点、虚线自定义取色环、薄描边序号符号与模糊强度滑条。
//! 工具栏第一行、第二行与字体列表面板共用，独立于 `draw` 与 `fontlist`。

use tiny_skia::{FillRule, LineCap, LineJoin, PathBuilder, Pixmap, Rect, Stroke, StrokeDash, Transform};

use crate::editor::{BadgeMark, BadgeStyle, Point, SerialFormat};
use crate::overlay::SelRect;
use crate::overlay::shape::{paint_of as paint, rounded_rect};
use crate::overlay::ui::Ui;
use crate::render;
use crate::render::text::{self as dwrite, FontSpec};
use crate::theme::Palette;

/// 工具栏文字尺寸基准值（字体名 / 字号 / 强度读数），经 `Ui` 缩放。
pub(super) const LABEL_SIZE_BASE: f32 = 13.0;
/// 模糊强度滑条映射区间（像素）。
pub(super) const BLUR_RADIUS_MIN: f32 = 4.0;
pub(super) const BLUR_RADIUS_MAX: f32 = 48.0;

/// 竖分隔线。
pub(super) fn divider(pixmap: &mut Pixmap, x: i32, y: i32, h: i32, p: &Palette) {
    if let Some(rect) = Rect::from_xywh(x as f32, y as f32, 1.0, h as f32) {
        pixmap.fill_rect(rect, &paint(p.divider), Transform::identity(), None);
    }
}

/// 字体名截断：超过 `max_w` 时逐字符减到刚好放得下，末尾加省略号。
pub(super) fn fit_name(name: &str, max_w: f32, spec: &FontSpec) -> String {
    if dwrite::measure(name, spec).0 <= max_w {
        return name.to_string();
    }
    let mut out = String::new();
    for ch in name.chars() {
        let mut cand = out.clone();
        cand.push(ch);
        cand.push('…');
        if dwrite::measure(&cand, spec).0 > max_w {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    out
}

/// 文字（左对齐，左边距可调）。
pub(super) fn left_text(pixmap: &mut Pixmap, r: SelRect, pad: i32, text: &str, spec: &FontSpec, color: [u8; 4]) {
    let (_, h) = dwrite::measure(text, spec);
    let x = (r.x + pad) as f32;
    let y = r.y as f32 + (r.h as f32 - h) / 2.0;
    dwrite::draw(pixmap, Point::new(x, y), text, spec, color, Transform::identity());
}

/// 文字（在矩形内水平居中）。
pub(super) fn centered_text(pixmap: &mut Pixmap, r: SelRect, text: &str, spec: &FontSpec, color: [u8; 4]) {
    let (w, h) = dwrite::measure(text, spec);
    let x = r.x as f32 + (r.w as f32 - w) / 2.0;
    let y = r.y as f32 + (r.h as f32 - h) / 2.0;
    dwrite::draw(pixmap, Point::new(x, y), text, spec, color, Transform::identity());
}

/// 浮动胶囊底板：实时折射液态玻璃全圆角胶囊（自动采样背后桌面像素做高斯磨砂、边缘折射与菲涅尔高光）。
pub(super) fn draw_pill(pixmap: &mut Pixmap, rect: SelRect, p: &Palette, ui: Ui) {
    let rad = (rect.h as f32 * 0.48).min(ui.f(18.0));
    crate::theme::chrome::draw_editorial_card(
        pixmap,
        rect,
        rad,
        p,
        ui.scale(),
        crate::theme::chrome::ShadowStyle::Compact,
    );
}

/// 第二行上下文液态玻璃浮动胶囊：独立通透悬浮体，饱满超椭圆曲率，告别生硬尖角气泡。
pub(super) fn draw_pill_with_caret(pixmap: &mut Pixmap, rect: SelRect, _anchor_x: i32, p: &Palette, ui: Ui) {
    let rad = (rect.h as f32 * 0.46).min(ui.f(16.0));
    crate::theme::chrome::draw_editorial_card(
        pixmap,
        rect,
        rad,
        p,
        ui.scale(),
        crate::theme::chrome::ShadowStyle::Compact,
    );
}

/// 填充圆点（可选 1px 描边）。
pub(super) fn draw_circle(pixmap: &mut Pixmap, cx: f32, cy: f32, radius: f32, fill: [u8; 4], border: Option<[u8; 4]>) {
    let mut pb = PathBuilder::new();
    pb.push_circle(cx, cy, radius);
    let Some(path) = pb.finish() else { return };
    pixmap.fill_path(&path, &paint(fill), FillRule::Winding, Transform::identity(), None);
    if let Some(bc) = border {
        let stroke = Stroke {
            width: 1.0,
            ..Default::default()
        };
        pixmap.stroke_path(&path, &paint(bc), &stroke, Transform::identity(), None);
    }
}

/// 圆形快捷色点的克制选中环。
pub(super) fn draw_circle_ring(pixmap: &mut Pixmap, cx: f32, cy: f32, radius: f32, color: [u8; 4], ui: Ui) {
    let mut pb = PathBuilder::new();
    pb.push_circle(cx, cy, radius);
    let Some(path) = pb.finish() else { return };
    let stroke = Stroke {
        width: ui.f(1.5),
        ..Default::default()
    };
    pixmap.stroke_path(&path, &paint(color), &stroke, Transform::identity(), None);
}

/// 自定义色槽尚未与预设区分开时绘制的虚线空心圆 + 居中细线 `+`（避免重复渲染红/橙色块）。
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_custom_swatch_cue(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    radius: f32,
    ring_color: [u8; 4],
    plus_color: [u8; 4],
    surface: [u8; 4],
    ui: Ui,
) {
    draw_circle(pixmap, cx, cy, radius, surface, None);
    let mut pb = PathBuilder::new();
    pb.push_circle(cx, cy, radius);
    if let Some(path) = pb.finish() {
        let stroke = Stroke {
            width: ui.f(1.15).max(1.0),
            line_cap: LineCap::Round,
            dash: StrokeDash::new(vec![ui.f(2.4), ui.f(2.2)], 0.0),
            ..Default::default()
        };
        pixmap.stroke_path(&path, &paint(ring_color), &stroke, Transform::identity(), None);
    }
    let arm = ui.f(2.6);
    let mut plus = PathBuilder::new();
    plus.move_to(cx - arm, cy);
    plus.line_to(cx + arm, cy);
    plus.move_to(cx, cy - arm);
    plus.line_to(cx, cy + arm);
    if let Some(path) = plus.finish() {
        let stroke = Stroke {
            width: ui.f(1.35).max(1.0),
            line_cap: LineCap::Round,
            ..Default::default()
        };
        pixmap.stroke_path(&path, &paint(plus_color), &stroke, Transform::identity(), None);
    }
}

/// 第一行序号按钮的对勾 / 叉号细线轮廓形态（与 `number.svg` 同圆半径、同 1.75px 归一化线宽）。
pub(super) fn draw_outlined_badge_mark(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    side: f32,
    mark: BadgeMark,
    color: [u8; 4],
) {
    // 对齐 `number.svg`：viewBox 圆 r=8.0、stroke=1.75、外扩包围盒边长 17.75、LIVE=0.76
    let k = side * 0.76 / 17.75;
    let r = 8.0 * k;
    let stroke = Stroke {
        width: (1.75 * k).max(1.1),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    let p = paint(color);
    let mut circle = PathBuilder::new();
    circle.push_circle(cx, cy, r);
    if let Some(path) = circle.finish() {
        pixmap.stroke_path(&path, &p, &stroke, Transform::identity(), None);
    }
    let mut sym = PathBuilder::new();
    match mark {
        BadgeMark::Check => {
            sym.move_to(cx - 3.3 * k, cy + 0.2 * k);
            sym.line_to(cx - 0.9 * k, cy + 2.7 * k);
            sym.line_to(cx + 3.5 * k, cy - 2.5 * k);
        }
        BadgeMark::Cross => {
            sym.move_to(cx - 2.7 * k, cy - 2.7 * k);
            sym.line_to(cx + 2.7 * k, cy + 2.7 * k);
            sym.move_to(cx + 2.7 * k, cy - 2.7 * k);
            sym.line_to(cx - 2.7 * k, cy + 2.7 * k);
        }
        BadgeMark::Num => return,
    }
    if let Some(path) = sym.finish() {
        pixmap.stroke_path(&path, &p, &stroke, Transform::identity(), None);
    }
}

/// 序号第二行样式按钮的实时迷你徽标预览（同时反映当前形态、外观样式、格式与下一序号）。
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_number_badge_mini(
    pixmap: &mut Pixmap,
    r: SelRect,
    mark: BadgeMark,
    style: BadgeStyle,
    format: SerialFormat,
    next_serial: u32,
    body: [u8; 4],
    ui: Ui,
) {
    let cx = r.x as f32 + r.w as f32 * 0.5 - ui.f(1.5);
    let cy = r.y as f32 + r.h as f32 * 0.5;
    let radius = (r.w.min(r.h) as f32 * 0.34).max(5.0);
    let contrast = render::contrast_ink(body);
    if mark != BadgeMark::Num {
        render::badge_preview(pixmap, Point::new(cx, cy), radius, mark.sample(), body, contrast);
        return;
    }
    let ring_w = (radius * 0.16).clamp(1.2, 2.2);
    match style {
        BadgeStyle::FilledCircle => {
            draw_circle(pixmap, cx, cy, radius, body, None);
        }
        BadgeStyle::OutlinedCircle => {
            draw_circle(pixmap, cx, cy, radius, body, None);
            let mut pb = PathBuilder::new();
            pb.push_circle(cx, cy, (radius - ring_w * 0.5).max(1.0));
            if let Some(path) = pb.finish() {
                let stroke = Stroke {
                    width: ring_w,
                    ..Default::default()
                };
                pixmap.stroke_path(&path, &paint(contrast), &stroke, Transform::identity(), None);
            }
        }
        BadgeStyle::HollowCircle => {
            let mut pb = PathBuilder::new();
            pb.push_circle(cx, cy, (radius - ring_w * 0.5).max(1.0));
            if let Some(path) = pb.finish() {
                let stroke = Stroke {
                    width: ring_w * 1.15,
                    ..Default::default()
                };
                pixmap.stroke_path(&path, &paint(body), &stroke, Transform::identity(), None);
            }
        }
        BadgeStyle::RoundedSquare => {
            let side = radius * 1.88;
            let sq = SelRect {
                x: (cx - side * 0.5).round() as i32,
                y: (cy - side * 0.5).round() as i32,
                w: side.round() as i32,
                h: side.round() as i32,
            };
            rounded_rect(pixmap, sq, (radius * 0.44).clamp(2.0, side * 0.5), body, None);
        }
        BadgeStyle::TextOnly => {}
    }

    let ink = match style {
        BadgeStyle::FilledCircle | BadgeStyle::OutlinedCircle | BadgeStyle::RoundedSquare => contrast,
        BadgeStyle::HollowCircle | BadgeStyle::TextOnly => body,
    };
    let text = format.format(next_serial.max(1));
    let mut font_size = radius * 1.35;
    if text.chars().count() >= 2 {
        font_size *= 0.8;
    }
    let mut spec = FontSpec::new(font_size.max(8.5));
    spec.bold = true;
    let (tw, th) = dwrite::measure(&text, &spec);
    let pos = Point::new(cx - tw * 0.5, cy - th * 0.5 + font_size * 0.06);
    if style == BadgeStyle::TextOnly {
        dwrite::draw_outlined(pixmap, pos, &text, &spec, ink, Transform::identity());
    } else {
        dwrite::draw(pixmap, pos, &text, &spec, ink, Transform::identity());
    }
}

/// 模糊强度滑条的轨道水平起止坐标（左右各内缩 7.5px 以容纳 12px 滑钮与 1.5px 描边）。
pub(super) fn slider_track_span(r: SelRect, ui: Ui) -> (f32, f32) {
    let pad = ui.f(7.5);
    let x0 = r.x as f32 + pad;
    let x1 = (r.x + r.w) as f32 - pad;
    (x0, x1.max(x0 + 1.0))
}

/// 模糊第二行可拖拽强度滑条：液态玻璃槽 + 光学蓝填充 + 雕塑晶透液态玻璃滑钮。
pub(super) fn draw_blur_slider(pixmap: &mut Pixmap, r: SelRect, radius: f32, active: bool, p: &Palette, ui: Ui) {
    let (x0, x1) = slider_track_span(r, ui);
    let cy = r.y as f32 + r.h as f32 * 0.5;
    let t = ((radius - BLUR_RADIUS_MIN) / (BLUR_RADIUS_MAX - BLUR_RADIUS_MIN)).clamp(0.0, 1.0);
    let dark = p.bg[0] < 128;
    crate::render::glass::render_glass_slider(pixmap, x0, x1, cy, t, active, dark, ui.scale());
}
