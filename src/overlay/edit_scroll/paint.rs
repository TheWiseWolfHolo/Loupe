// SPDX-License-Identifier: GPL-3.0-only
use super::*;

/// 绘制滚动视口外缘克制 1px 暖色边框（锁定选区不画多余缩放手柄）。
pub(in crate::overlay) fn draw_scroll_frame(display: &mut Pixmap, sel: SelRect, p: &Palette, ui: Ui) {
    let Some(rect) = Rect::from_xywh(
        sel.x as f32 - 0.5,
        sel.y as f32 - 0.5,
        sel.w as f32 + 1.0,
        sel.h as f32 + 1.0,
    ) else {
        return;
    };
    let mut pb = PathBuilder::new();
    pb.push_rect(rect);
    let Some(path) = pb.finish() else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color_rgba8(p.accent[0], p.accent[1], p.accent[2], 215);
    let stroke = Stroke {
        width: ui.f(1.25).max(1.0),
        ..Default::default()
    };
    display.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

/// 绘制外置独立浮动胶囊滚动条（右侧垂直 / 底部水平，0px 遮挡图像；仅与 `region` 相交的轴重绘，防半透明叠暗）。
pub(in crate::overlay) fn draw_scrollbars(
    display: &mut Pixmap,
    sel: SelRect,
    es: &EditScroll,
    region: SelRect,
    p: &Palette,
    ui: Ui,
) {
    let min_thumb = ui.px(THUMB_MIN_LEN_BASE);
    let rest_t = ui.f(THUMB_REST_THICK_BASE).max(3.0);
    let active_t = ui.f(THUMB_ACTIVE_THICK_BASE).max(rest_t + 1.5);
    let t_blend = ((es.bar_alpha - REST_ALPHA) / (ACTIVE_ALPHA - REST_ALPHA)).clamp(0.0, 1.0);
    let dark = p.bg[0] < 128;

    let draw_axis =
        |dst: &mut Pixmap, axis: ScrollAxis, rail: SelRect, scroll: i32, max_s: i32, vlen: i32, flen: i32| {
            let is_drag = es.drag.is_some_and(|d| d.axis == axis);
            let is_hover = es.hover_axis == Some(axis) || is_drag;
            let active_k = if is_hover { 1.0 } else { t_blend };
            let thick = rest_t + (active_t - rest_t) * active_k;

            // 柔和玻璃感底轨：无论窗口背后是纯白网页还是纯黑终端，外置滚槽始终清晰可辨
            let track_r = match axis {
                ScrollAxis::Vertical => {
                    let tw = (active_t + ui.f(3.0)).round() as i32;
                    SelRect {
                        x: rail.x + (rail.w - tw) / 2,
                        y: rail.y,
                        w: tw.max(4),
                        h: rail.h,
                    }
                }
                ScrollAxis::Horizontal => {
                    let th = (active_t + ui.f(3.0)).round() as i32;
                    SelRect {
                        x: rail.x,
                        y: rail.y + (rail.h - th) / 2,
                        w: rail.w,
                        h: th.max(4),
                    }
                }
            };
            let track_alpha = (if is_hover { 210.0 } else { 135.0 + 60.0 * active_k }).round() as u8;
            let track_bg = [p.bg[0], p.bg[1], p.bg[2], track_alpha];
            let track_border = [p.border[0], p.border[1], p.border[2], if is_hover { 170 } else { 110 }];
            rounded_rect(
                dst,
                track_r,
                (track_r.w.min(track_r.h) as f32) * 0.5,
                track_bg,
                Some(track_border),
            );

            let track_len = match axis {
                ScrollAxis::Vertical => rail.h,
                ScrollAxis::Horizontal => rail.w,
            };
            let (off, len) = thumb_span(scroll, max_s, vlen, flen, track_len, min_thumb);
            let thumb_rect = match axis {
                ScrollAxis::Vertical => {
                    let tw = thick.round() as i32;
                    SelRect {
                        x: rail.x + (rail.w - tw) / 2,
                        y: rail.y + off,
                        w: tw.max(2),
                        h: len.max(4),
                    }
                }
                ScrollAxis::Horizontal => {
                    let th = thick.round() as i32;
                    SelRect {
                        x: rail.x + off,
                        y: rail.y + (rail.h - th) / 2,
                        w: len.max(4),
                        h: th.max(2),
                    }
                }
            };

            let thumb_col = if is_drag {
                p.accent_text
            } else if is_hover {
                p.accent
            } else if t_blend > 0.12 {
                // 刚滚轮滚动时过渡到暖陶土，清晰反馈当前位置
                let mix = |a: u8, b: u8| (a as f32 * (1.0 - t_blend) + b as f32 * t_blend).round() as u8;
                let rest_rgb = if dark { [214, 211, 204] } else { [124, 118, 110] };
                [
                    mix(rest_rgb[0], p.accent[0]),
                    mix(rest_rgb[1], p.accent[1]),
                    mix(rest_rgb[2], p.accent[2]),
                    (148.0 + 92.0 * t_blend).round() as u8,
                ]
            } else if dark {
                [214, 211, 204, 138]
            } else {
                [118, 112, 104, 145]
            };

            rounded_rect(
                dst,
                thumb_rect,
                (thumb_rect.w.min(thumb_rect.h) as f32) * 0.5,
                thumb_col,
                None,
            );
        };

    if es.has_v() {
        let rail = v_rail_rect(sel, ui);
        if super::super::geometry::intersect_rect(expand_rect(rail, 4), region).is_some() {
            draw_axis(
                display,
                ScrollAxis::Vertical,
                rail,
                es.scroll_y,
                es.max_scroll_y,
                sel.h,
                es.full_h,
            );
        }
    }
    if es.has_h() {
        let rail = h_rail_rect(sel, ui);
        if super::super::geometry::intersect_rect(expand_rect(rail, 4), region).is_some() {
            draw_axis(
                display,
                ScrollAxis::Horizontal,
                rail,
                es.scroll_x,
                es.max_scroll_x,
                sel.w,
                es.full_w,
            );
        }
    }
}

/// 返回滚动条与顶部位置胶囊各自的脏区包围盒（供脏区外扩，防局部重叠导致半透明叠暗）。
pub(in crate::overlay) fn chrome_rects(sel: SelRect, es: &EditScroll, display_w: i32, ui: Ui) -> [Option<SelRect>; 3] {
    let v = es.has_v().then(|| expand_rect(v_rail_rect(sel, ui), 4));
    let h = es.has_h().then(|| expand_rect(h_rail_rect(sel, ui), 4));
    let text = format_position_pill(es.scroll_x, es.scroll_y, sel.w, sel.h, es.full_w, es.full_h);
    let pill = Some(expand_rect(position_pill_rect(sel, display_w, &text, ui), 10));
    [v, h, pill]
}

/// 绘制顶部居中悬浮位置胶囊（Claude Editorial 暖底 + 陶土状态点 + 等宽位置读数；仅与 `region` 相交时绘制）。
pub(in crate::overlay) fn draw_position_pill(
    display: &mut Pixmap,
    sel: SelRect,
    es: &EditScroll,
    region: SelRect,
    p: &Palette,
    ui: Ui,
) {
    let text = format_position_pill(es.scroll_x, es.scroll_y, sel.w, sel.h, es.full_w, es.full_h);
    let pill = position_pill_rect(sel, display.width() as i32, &text, ui);
    if super::super::geometry::intersect_rect(expand_rect(pill, 10), region).is_none() {
        return;
    }
    let radius = pill.h as f32 * 0.5;
    crate::theme::chrome::draw_floating_surface(
        display,
        pill,
        radius,
        [p.bg[0], p.bg[1], p.bg[2], 246],
        Some(p.border),
        ui.scale(),
        crate::theme::chrome::ShadowStyle::Compact,
    );

    let pad_x = ui.f(HUD_PAD_X_BASE);
    let dot_r = ui.f(HUD_DOT_R_BASE);
    let cx = pill.x as f32 + pad_x + dot_r;
    let cy = pill.y as f32 + pill.h as f32 * 0.5;
    let mut pb = PathBuilder::new();
    pb.push_circle(cx, cy, dot_r);
    if let Some(path) = pb.finish() {
        display.fill_path(
            &path,
            &paint_of(p.accent),
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    let spec = FontSpec::mono_medium(ui.f(HUD_FONT_BASE));
    let (_, th) = dwrite::measure(&text, &spec);
    let tx = cx + dot_r + ui.f(HUD_DOT_GAP_BASE);
    let ty = pill.y as f32 + (pill.h as f32 - th) * 0.5;
    dwrite::draw(display, Point::new(tx, ty), &text, &spec, p.text, Transform::identity());
}
