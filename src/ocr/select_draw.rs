// SPDX-License-Identifier: GPL-3.0-only
//! 原位 OCR 选字层绘制（Claude Editorial 视觉语言）：
//! 柔暗遮罩 + 可选文字行细轮廓 + 暖陶土精准字符高亮 + 二维码角标 + 分裂主按钮浮动操作条与锚定下拉菜单。

use tiny_skia::{FillRule, LineCap, LineJoin, PathBuilder, Pixmap, Rect, Stroke, Transform};

use crate::editor::Point;
use crate::overlay::geometry::SelRect;
use crate::overlay::shape::{paint_of, rounded_path, rounded_rect};
use crate::overlay::ui::Ui;
use crate::render::text::{self as dwrite, FontSpec};
use crate::settings::tuning::{self, OcrPrimaryAction, PunctuationMode};
use crate::theme::{ACCENT_RGB, Palette};

use super::barcode::BarcodeResult;
use super::select::{BarButton, MenuAction, MenuItemHit, OcrState, OcrView};
use super::{OcrDocument, QrResult};

/// 在 `pixmap` 上叠加绘制整个 OCR 交互层（覆盖层与贴图窗口共用）。
pub fn render(pixmap: &mut Pixmap, view: &OcrView, host: SelRect, origin: (f32, f32), scale: f32, p: &Palette, ui: Ui) {
    if !view.should_render() {
        return;
    }

    let showing_inplace = view.inplace_visible && view.inplace_overlay.is_some();

    // 1) 原位译文叠加层（若已开启，直接绘在宿主内容区域内并裁切到 host 范围，防溢出下方透明操作条区）
    if showing_inplace && let Some(overlay_pm) = view.inplace_overlay.as_ref() {
        draw_inplace_clipped(pixmap, overlay_pm, host, origin, scale);
    }

    // 2) 显式模式绘制轻柔暖暗遮罩；静默模式或原位译文展示态保持画面清晰通透
    if !view.quiet
        && !showing_inplace
        && let Some(r) = Rect::from_xywh(host.x as f32, host.y as f32, host.w as f32, host.h as f32)
    {
        pixmap.fill_rect(r, &paint_of([20, 20, 19, 36]), Transform::identity(), None);
    }

    if let OcrState::Ready(doc) = &view.state {
        draw_lines_and_selection(pixmap, doc, view, host, origin, scale, showing_inplace);
        if !view.quiet && !showing_inplace {
            for qr in &doc.qrs {
                draw_qr_brackets(pixmap, qr, host, origin, scale);
            }
            for bc in &doc.barcodes {
                draw_barcode_box(pixmap, bc, host, origin, scale);
            }
        }
    }

    if let Some(bar) = view.bar_rect {
        draw_bar(pixmap, view, bar, p, ui);
    }
    if view.menu_open
        && let Some(menu) = view.menu_rect
    {
        draw_dropdown(pixmap, view, menu, p, ui);
    }
}

fn draw_inplace_clipped(pixmap: &mut Pixmap, overlay_pm: &Pixmap, host: SelRect, origin: (f32, f32), scale: f32) {
    let mut clip = tiny_skia::Mask::new(pixmap.width(), pixmap.height());
    if let Some(ref mut m) = clip
        && let Some(rect) = Rect::from_xywh(host.x as f32, host.y as f32, host.w as f32, host.h as f32)
    {
        let mut pb = PathBuilder::new();
        pb.push_rect(rect);
        if let Some(path) = pb.finish() {
            m.fill_path(&path, FillRule::Winding, false, Transform::identity());
        }
    }
    let quality = if (scale - 1.0).abs() < 1e-3 {
        tiny_skia::FilterQuality::Nearest
    } else {
        tiny_skia::FilterQuality::Bilinear
    };
    let paint = tiny_skia::PixmapPaint {
        opacity: 1.0,
        blend_mode: tiny_skia::BlendMode::SourceOver,
        quality,
    };
    let tr = Transform::from_scale(scale, scale).post_translate(origin.0, origin.1);
    pixmap.draw_pixmap(0, 0, overlay_pm.as_ref(), &paint, tr, clip.as_ref());
}

fn intersect_host(r: SelRect, host: SelRect) -> Option<SelRect> {
    let x0 = r.x.max(host.x);
    let y0 = r.y.max(host.y);
    let x1 = (r.x + r.w).min(host.x + host.w);
    let y1 = (r.y + r.h).min(host.y + host.h);
    (x1 > x0 && y1 > y0).then_some(SelRect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    })
}

fn draw_lines_and_selection(
    pixmap: &mut Pixmap,
    doc: &OcrDocument,
    view: &OcrView,
    host: SelRect,
    origin: (f32, f32),
    scale: f32,
    showing_inplace: bool,
) {
    // 1) 显式模式绘制全部已识别文本行的克制细框；静默模式或原位译文展示态不画未选中行框
    if !view.quiet && !showing_inplace {
        let outline_paint = paint_of([ACCENT_RGB[0], ACCENT_RGB[1], ACCENT_RGB[2], 78]);
        let outline_fill = paint_of([250, 249, 245, 22]);
        let stroke = Stroke {
            width: 1.0,
            ..Default::default()
        };
        for line in &doc.lines {
            let Some(r) = intersect_host(map_box(line.bbox, origin, scale), host) else {
                continue;
            };
            if let Some(path) = rounded_path(r, 3.0) {
                pixmap.fill_path(&path, &outline_fill, FillRule::Winding, Transform::identity(), None);
                pixmap.stroke_path(&path, &outline_paint, &stroke, Transform::identity(), None);
            }
        }
    }

    // 2) 选中字符高亮（每行合并成一块柔和暖陶土色块 + 清晰底边；裁切到 host 防溢出滚动视口外）
    let Some((start, end)) = view.selection_span() else {
        return;
    };
    let sel_fill = paint_of([ACCENT_RGB[0], ACCENT_RGB[1], ACCENT_RGB[2], 108]);
    let sel_edge = paint_of([ACCENT_RGB[0], ACCENT_RGB[1], ACCENT_RGB[2], 210]);
    for (li, line) in doc
        .lines
        .iter()
        .enumerate()
        .take(end.line.saturating_add(1))
        .skip(start.line)
    {
        let c0 = if li == start.line { start.ch } else { 0 };
        let c1 = if li == end.line {
            end.ch.min(line.chars.len())
        } else {
            line.chars.len()
        };
        if c0 >= c1 {
            continue;
        }
        let mut x0 = f32::INFINITY;
        let mut y0 = f32::INFINITY;
        let mut x1 = f32::NEG_INFINITY;
        let mut y1 = f32::NEG_INFINITY;
        for ch in &line.chars[c0..c1] {
            x0 = x0.min(ch.rect[0]);
            y0 = y0.min(ch.rect[1]);
            x1 = x1.max(ch.rect[2]);
            y1 = y1.max(ch.rect[3]);
        }
        let Some(r) = intersect_host(map_box([x0, y0, x1, y1], origin, scale), host) else {
            continue;
        };
        if let Some(path) = rounded_path(r, 3.0) {
            pixmap.fill_path(&path, &sel_fill, FillRule::Winding, Transform::identity(), None);
        }
        if let Some(under) = Rect::from_xywh(r.x as f32, (r.y + r.h - 2).max(r.y) as f32, r.w as f32, 2.0) {
            pixmap.fill_rect(under, &sel_edge, Transform::identity(), None);
        }
    }
}

fn draw_qr_brackets(pixmap: &mut Pixmap, qr: &QrResult, host: SelRect, origin: (f32, f32), scale: f32) {
    let pts: [[f32; 2]; 4] = qr.quad.map(|[x, y]| [origin.0 + x * scale, origin.1 + y * scale]);
    let min_x = pts.iter().map(|p| p[0]).fold(f32::INFINITY, f32::min);
    let min_y = pts.iter().map(|p| p[1]).fold(f32::INFINITY, f32::min);
    let max_x = pts.iter().map(|p| p[0]).fold(f32::NEG_INFINITY, f32::max);
    let max_y = pts.iter().map(|p| p[1]).fold(f32::NEG_INFINITY, f32::max);
    if max_x <= host.x as f32
        || min_x >= (host.x + host.w) as f32
        || max_y <= host.y as f32
        || min_y >= (host.y + host.h) as f32
    {
        return;
    }
    let mut pb = PathBuilder::new();
    pb.move_to(pts[0][0], pts[0][1]);
    for p in &pts[1..] {
        pb.line_to(p[0], p[1]);
    }
    pb.close();
    if let Some(path) = pb.finish() {
        let mut clip = tiny_skia::Mask::new(pixmap.width(), pixmap.height());
        if let Some(ref mut m) = clip
            && let Some(rect) = Rect::from_xywh(host.x as f32, host.y as f32, host.w as f32, host.h as f32)
        {
            let mut cpb = PathBuilder::new();
            cpb.push_rect(rect);
            if let Some(cpath) = cpb.finish() {
                m.fill_path(&cpath, FillRule::Winding, false, Transform::identity());
            }
        }
        let stroke = Stroke {
            width: 2.0,
            ..Default::default()
        };
        pixmap.stroke_path(
            &path,
            &paint_of([ACCENT_RGB[0], ACCENT_RGB[1], ACCENT_RGB[2], 235]),
            &stroke,
            Transform::identity(),
            clip.as_ref(),
        );
    }
}

fn draw_barcode_box(pixmap: &mut Pixmap, bc: &BarcodeResult, host: SelRect, origin: (f32, f32), scale: f32) {
    let Some(r) = intersect_host(map_box(bc.bbox, origin, scale), host) else {
        return;
    };
    if let Some(path) = rounded_path(r, 3.0) {
        let stroke = Stroke {
            width: 2.0,
            ..Default::default()
        };
        pixmap.stroke_path(
            &path,
            &paint_of([ACCENT_RGB[0], ACCENT_RGB[1], ACCENT_RGB[2], 235]),
            &stroke,
            Transform::identity(),
            None,
        );
    }
}

fn draw_bar(pixmap: &mut Pixmap, view: &OcrView, bar: SelRect, p: &Palette, ui: Ui) {
    let radius = if view.bar_hits.is_empty() {
        ui.f(8.0)
    } else {
        ui.f(10.0)
    };
    rounded_rect(pixmap, bar, radius, p.bg, Some(p.border));

    // 分裂主按钮唯一实心 CTA 容器
    if let Some(group) = view.primary_group_rect {
        rounded_rect(pixmap, group, ui.f(6.0), p.accent, None);
    }

    let btn_spec = FontSpec::ui_medium(ui.f(12.5));
    let mut primary_rect = None;
    let mut menu_btn_rect = None;

    for (r, btn, label) in &view.bar_hits {
        let hovered = view.hover_btn == Some(*btn);
        match btn {
            BarButton::Primary => {
                primary_rect = Some(*r);
                if view.primary_group_rect.is_none() {
                    rounded_rect(pixmap, *r, ui.f(6.0), p.accent, None);
                } else if hovered {
                    fill_half_rounded(pixmap, *r, ui.f(6.0), true, [255, 255, 255, 24]);
                }
                let (tw, th) = dwrite::measure(label, &btn_spec);
                let tx = r.x as f32 + (r.w as f32 - tw) / 2.0;
                let ty = r.y as f32 + (r.h as f32 - th) / 2.0;
                dwrite::draw(
                    pixmap,
                    Point::new(tx, ty),
                    label,
                    &btn_spec,
                    p.on_accent,
                    Transform::identity(),
                );
            }
            BarButton::PrimaryMenu => {
                menu_btn_rect = Some(*r);
                if hovered || view.menu_open {
                    fill_half_rounded(pixmap, *r, ui.f(6.0), false, [255, 255, 255, 30]);
                }
                draw_chevron_down(pixmap, *r, p.on_accent, ui);
            }
            BarButton::Close => {
                if hovered {
                    rounded_rect(pixmap, *r, ui.f(6.0), p.row_hover, None);
                }
                let ink = if hovered { p.text } else { p.text_dim };
                draw_close_icon(pixmap, *r, ink, ui);
            }
            BarButton::MarkupHighlight => {
                if hovered {
                    rounded_rect(pixmap, *r, ui.f(6.0), p.row_hover, None);
                }
                draw_markup_highlight_icon(pixmap, *r, p, ui);
            }
            BarButton::MarkupWavy => {
                if hovered {
                    rounded_rect(pixmap, *r, ui.f(6.0), p.row_hover, None);
                }
                draw_markup_wavy_icon(pixmap, *r, p, ui);
            }
            BarButton::MarkupUnderline => {
                if hovered {
                    rounded_rect(pixmap, *r, ui.f(6.0), p.row_hover, None);
                }
                draw_markup_underline_icon(pixmap, *r, p, ui);
            }
            BarButton::MarkupStrike => {
                if hovered {
                    rounded_rect(pixmap, *r, ui.f(6.0), p.row_hover, None);
                }
                draw_markup_strike_icon(pixmap, *r, p, ui);
            }
            BarButton::ToggleInplace => {
                let (bg, border, fg) = if view.inplace_visible {
                    (p.accent_soft, Some(p.accent), p.accent_text)
                } else if hovered {
                    (p.row_hover, Some(p.border), p.text)
                } else {
                    (p.surface, Some(p.border), p.text)
                };
                rounded_rect(pixmap, *r, ui.f(6.0), bg, border);
                let (tw, th) = dwrite::measure(label, &btn_spec);
                let tx = r.x as f32 + (r.w as f32 - tw) / 2.0;
                let ty = r.y as f32 + (r.h as f32 - th) / 2.0;
                dwrite::draw(pixmap, Point::new(tx, ty), label, &btn_spec, fg, Transform::identity());
            }
            // 所有次级快捷项均为无边框幽灵按钮：静息透明，仅悬停显柔和胶囊底；
            // 若按钮本身承载实心主 CTA 容器（如缺模型/失败态的 `CloudOcr`），按主按钮高对比反白绘制。
            _ => {
                let is_primary_cta = view
                    .primary_group_rect
                    .is_some_and(|g| r.x >= g.x && r.x + r.w <= g.x + g.w && r.y >= g.y && r.y + r.h <= g.y + g.h);
                if is_primary_cta {
                    if hovered {
                        rounded_rect(pixmap, *r, ui.f(6.0), [255, 255, 255, 24], None);
                    }
                } else if hovered {
                    rounded_rect(pixmap, *r, ui.f(6.0), p.row_hover, None);
                }
                let fg = if is_primary_cta { p.on_accent } else { p.text };
                let (tw, th) = dwrite::measure(label, &btn_spec);
                let tx = r.x as f32 + (r.w as f32 - tw) / 2.0;
                let ty = r.y as f32 + (r.h as f32 - th) / 2.0;
                dwrite::draw(pixmap, Point::new(tx, ty), label, &btn_spec, fg, Transform::identity());
            }
        }
    }

    // 分裂主按钮左文与右 `▾` 之间的克制内细线
    if let (Some(_), Some(mr)) = (primary_rect, menu_btn_rect) {
        let sep_h = ui.f(14.0);
        let sep_y = mr.y as f32 + (mr.h as f32 - sep_h) * 0.5;
        if let Some(line) = Rect::from_xywh(mr.x as f32, sep_y, 1.0, sep_h) {
            let hairline = [p.on_accent[0], p.on_accent[1], p.on_accent[2], 74];
            pixmap.fill_rect(line, &paint_of(hairline), Transform::identity(), None);
        }
    }

    // 各功能分组之间的 1px 竖向细分隔线
    let div_h = ui.f(16.0);
    let div_y = bar.y as f32 + (bar.h as f32 - div_h) * 0.5;
    for &dx in &view.bar_dividers {
        if let Some(line) = Rect::from_xywh(dx as f32, div_y, 1.0, div_h) {
            pixmap.fill_rect(line, &paint_of(p.divider), Transform::identity(), None);
        }
    }

    // 静默闪现或等宽状态读数
    if let Some(sr) = view.status_rect {
        let text = view.status_text();
        let spec = FontSpec::mono(ui.f(11.5));
        let (tw, th) = dwrite::measure(&text, &spec);
        let color = if view.active_flash().is_some() {
            p.success
        } else {
            p.text_dim
        };
        let tx = if view.bar_hits.is_empty() {
            sr.x as f32 + ((sr.w as f32 - tw) / 2.0).max(0.0)
        } else {
            sr.x as f32
        };
        dwrite::draw(
            pixmap,
            Point::new(tx, sr.y as f32 + (sr.h as f32 - th) / 2.0),
            &text,
            &spec,
            color,
            Transform::identity(),
        );
    }
}

fn draw_dropdown(pixmap: &mut Pixmap, view: &OcrView, menu: SelRect, p: &Palette, ui: Ui) {
    rounded_rect(pixmap, menu, ui.f(10.0), p.bg, Some(p.border));

    let label_spec = FontSpec::ui_medium(ui.f(12.5));
    let key_spec = FontSpec::mono(ui.f(11.0));
    let dot_d = ui.px(5.0).max(4);
    let left_pad = ui.px(10.0);
    let text_x_off = left_pad + dot_d + ui.px(8.0);
    let right_pad = ui.px(10.0);

    for item in &view.menu_hits {
        let hovered = view.hover_menu == Some(item.action);
        if hovered {
            rounded_rect(pixmap, item.rect, ui.f(6.0), p.row_hover, None);
        }
        if item.active {
            let dot = SelRect {
                x: item.rect.x + left_pad,
                y: item.rect.y + (item.rect.h - dot_d) / 2,
                w: dot_d,
                h: dot_d,
            };
            rounded_rect(pixmap, dot, dot_d as f32 * 0.5, p.accent, None);
        }
        let fg = if item.active { p.accent_text } else { p.text };
        let (_, th) = dwrite::measure(item.label, &label_spec);
        let ly = item.rect.y as f32 + (item.rect.h as f32 - th) * 0.5;
        dwrite::draw(
            pixmap,
            Point::new((item.rect.x + text_x_off) as f32, ly),
            item.label,
            &label_spec,
            fg,
            Transform::identity(),
        );
        if !item.shortcut.is_empty() {
            let (kw, kh) = dwrite::measure(item.shortcut, &key_spec);
            let kx = (item.rect.x + item.rect.w - right_pad) as f32 - kw;
            let ky = item.rect.y as f32 + (item.rect.h as f32 - kh) * 0.5;
            dwrite::draw(
                pixmap,
                Point::new(kx, ky),
                item.shortcut,
                &key_spec,
                p.text_dim,
                Transform::identity(),
            );
        }
    }

    let inset = ui.px(8.0);
    for &dy in &view.menu_dividers {
        if let Some(rule) = Rect::from_xywh(
            (menu.x + inset) as f32,
            dy as f32,
            (menu.w - inset * 2).max(1) as f32,
            1.0,
        ) {
            pixmap.fill_rect(rule, &paint_of(p.divider), Transform::identity(), None);
        }
    }
}

/// 单侧圆角填充（`round_left = true` 仅左侧两角圆润，右侧贴齐分裂细线；`false` 反之）。
fn fill_half_rounded(pixmap: &mut Pixmap, r: SelRect, radius: f32, round_left: bool, color: [u8; 4]) {
    let Some(rect) = Rect::from_ltrb(
        r.x as f32 + 0.5,
        r.y as f32 + 0.5,
        (r.x + r.w) as f32 - 0.5,
        (r.y + r.h) as f32 - 0.5,
    ) else {
        return;
    };
    let rad = radius.min(rect.width() * 0.5).min(rect.height() * 0.5);
    let k = rad * 0.552_284_8;
    let (x0, y0, x1, y1) = (rect.left(), rect.top(), rect.right(), rect.bottom());
    let mut pb = PathBuilder::new();
    if round_left {
        pb.move_to(x0 + rad, y0);
        pb.line_to(x1, y0);
        pb.line_to(x1, y1);
        pb.line_to(x0 + rad, y1);
        pb.cubic_to(x0 + rad - k, y1, x0, y1 - rad + k, x0, y1 - rad);
        pb.line_to(x0, y0 + rad);
        pb.cubic_to(x0, y0 + rad - k, x0 + rad - k, y0, x0 + rad, y0);
    } else {
        pb.move_to(x0, y0);
        pb.line_to(x1 - rad, y0);
        pb.cubic_to(x1 - rad + k, y0, x1, y0 + rad - k, x1, y0 + rad);
        pb.line_to(x1, y1 - rad);
        pb.cubic_to(x1, y1 - rad + k, x1 - rad + k, y1, x1 - rad, y1);
        pb.line_to(x0, y1);
    }
    pb.close();
    if let Some(path) = pb.finish() {
        pixmap.fill_path(&path, &paint_of(color), FillRule::Winding, Transform::identity(), None);
    }
}

fn draw_chevron_down(pixmap: &mut Pixmap, r: SelRect, color: [u8; 4], ui: Ui) {
    let cx = r.x as f32 + r.w as f32 * 0.5;
    let cy = r.y as f32 + r.h as f32 * 0.5;
    let dx = ui.f(3.6);
    let dy = ui.f(2.1);
    let mut pb = PathBuilder::new();
    pb.move_to(cx - dx, cy - dy * 0.6);
    pb.line_to(cx, cy + dy);
    pb.line_to(cx + dx, cy - dy * 0.6);
    if let Some(path) = pb.finish() {
        let stroke = Stroke {
            width: ui.f(1.5).max(1.2),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        pixmap.stroke_path(&path, &paint_of(color), &stroke, Transform::identity(), None);
    }
}

fn draw_close_icon(pixmap: &mut Pixmap, r: SelRect, color: [u8; 4], ui: Ui) {
    let cx = r.x as f32 + r.w as f32 * 0.5;
    let cy = r.y as f32 + r.h as f32 * 0.5;
    let half = ui.f(4.2);
    let mut pb = PathBuilder::new();
    pb.move_to(cx - half, cy - half);
    pb.line_to(cx + half, cy + half);
    pb.move_to(cx + half, cy - half);
    pb.line_to(cx - half, cy + half);
    if let Some(path) = pb.finish() {
        let stroke = Stroke {
            width: ui.f(1.5).max(1.2),
            line_cap: LineCap::Round,
            ..Default::default()
        };
        pixmap.stroke_path(&path, &paint_of(color), &stroke, Transform::identity(), None);
    }
}

/// 荧光笔图标：斜切笔尖 + 暖黄底条。
fn draw_markup_highlight_icon(pixmap: &mut Pixmap, r: SelRect, p: &Palette, ui: Ui) {
    let cx = r.x as f32 + r.w as f32 * 0.5;
    let cy = r.y as f32 + r.h as f32 * 0.5;
    let s = ui.f(1.0);
    let is_dark = p.bg[0] < 128;
    let yellow = if is_dark {
        [255, 224, 92, 255]
    } else {
        [240, 190, 34, 255]
    };

    // 底部暖黄荧光条
    let bar_rect = SelRect {
        x: (cx - 5.8 * s).round() as i32,
        y: (cy + 3.8 * s).round() as i32,
        w: (11.6 * s).round().max(4.0) as i32,
        h: (2.6 * s).round().max(2.0) as i32,
    };
    rounded_rect(pixmap, bar_rect, 1.2 * s, yellow, None);

    // 荧光笔斜切笔尖暖黄填色
    let mut nib = PathBuilder::new();
    nib.move_to(cx - 1.6 * s, cy - 0.6 * s);
    nib.line_to(cx + 1.2 * s, cy + 2.2 * s);
    nib.line_to(cx - 1.1 * s, cy + 2.8 * s);
    nib.line_to(cx - 3.4 * s, cy + 2.0 * s);
    nib.close();
    if let Some(path) = nib.finish() {
        pixmap.fill_path(&path, &paint_of(yellow), FillRule::Winding, Transform::identity(), None);
    }

    // 笔身与笔尖轮廓描边
    let mut body = PathBuilder::new();
    body.move_to(cx - 1.6 * s, cy - 0.6 * s);
    body.line_to(cx + 2.4 * s, cy - 4.6 * s);
    body.line_to(cx + 5.2 * s, cy - 1.8 * s);
    body.line_to(cx + 1.2 * s, cy + 2.2 * s);
    body.close();
    body.move_to(cx - 1.6 * s, cy - 0.6 * s);
    body.line_to(cx - 3.4 * s, cy + 2.0 * s);
    body.line_to(cx - 1.1 * s, cy + 2.8 * s);
    body.line_to(cx + 1.2 * s, cy + 2.2 * s);
    if let Some(path) = body.finish() {
        let stroke = Stroke {
            width: ui.f(1.3).max(1.1),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        pixmap.stroke_path(&path, &paint_of(p.text), &stroke, Transform::identity(), None);
    }
}

/// 波浪线图标：上方紧凑 `U` + 下方暖陶土正弦波浪 `~`。
fn draw_markup_wavy_icon(pixmap: &mut Pixmap, r: SelRect, p: &Palette, ui: Ui) {
    let cx = r.x as f32 + r.w as f32 * 0.5;
    let cy = r.y as f32 + r.h as f32 * 0.5;
    let s = ui.f(1.0);

    let mut u_pb = PathBuilder::new();
    u_pb.move_to(cx - 3.1 * s, cy - 5.6 * s);
    u_pb.line_to(cx - 3.1 * s, cy - 1.7 * s);
    u_pb.cubic_to(
        cx - 3.1 * s,
        cy + 1.1 * s,
        cx + 3.1 * s,
        cy + 1.1 * s,
        cx + 3.1 * s,
        cy - 1.7 * s,
    );
    u_pb.line_to(cx + 3.1 * s, cy - 5.6 * s);
    if let Some(path) = u_pb.finish() {
        let stroke = Stroke {
            width: ui.f(1.45).max(1.2),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        pixmap.stroke_path(&path, &paint_of(p.text), &stroke, Transform::identity(), None);
    }

    // 1.5 周期正弦波浪（3 段舒展弧峰，96 DPI 下同样清晰可辨）
    let mut wave = PathBuilder::new();
    let x0 = cx - 5.8 * s;
    let span = 11.6 * s;
    let base_y = cy + 4.4 * s;
    let amp = 1.65 * s;
    let steps = 24usize;
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let x = x0 + span * t;
        let y = base_y - amp * (t * 3.0 * std::f32::consts::PI).sin();
        if i == 0 {
            wave.move_to(x, y);
        } else {
            wave.line_to(x, y);
        }
    }
    if let Some(path) = wave.finish() {
        let stroke = Stroke {
            width: ui.f(1.6).max(1.35),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        pixmap.stroke_path(
            &path,
            &paint_of([ACCENT_RGB[0], ACCENT_RGB[1], ACCENT_RGB[2], 255]),
            &stroke,
            Transform::identity(),
            None,
        );
    }
}

/// 直线下划线图标：`U` + 暖陶土底部直线。
fn draw_markup_underline_icon(pixmap: &mut Pixmap, r: SelRect, p: &Palette, ui: Ui) {
    let cx = r.x as f32 + r.w as f32 * 0.5;
    let cy = r.y as f32 + r.h as f32 * 0.5;
    let s = ui.f(1.0);

    let mut u_pb = PathBuilder::new();
    u_pb.move_to(cx - 3.2 * s, cy - 5.4 * s);
    u_pb.line_to(cx - 3.2 * s, cy - 1.1 * s);
    u_pb.cubic_to(
        cx - 3.2 * s,
        cy + 1.9 * s,
        cx + 3.2 * s,
        cy + 1.9 * s,
        cx + 3.2 * s,
        cy - 1.1 * s,
    );
    u_pb.line_to(cx + 3.2 * s, cy - 5.4 * s);
    if let Some(path) = u_pb.finish() {
        let stroke = Stroke {
            width: ui.f(1.45).max(1.2),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        pixmap.stroke_path(&path, &paint_of(p.text), &stroke, Transform::identity(), None);
    }

    let mut line = PathBuilder::new();
    line.move_to(cx - 5.4 * s, cy + 4.8 * s);
    line.line_to(cx + 5.4 * s, cy + 4.8 * s);
    if let Some(path) = line.finish() {
        let stroke = Stroke {
            width: ui.f(1.75).max(1.45),
            line_cap: LineCap::Round,
            ..Default::default()
        };
        pixmap.stroke_path(
            &path,
            &paint_of([ACCENT_RGB[0], ACCENT_RGB[1], ACCENT_RGB[2], 255]),
            &stroke,
            Transform::identity(),
            None,
        );
    }
}

/// 删除线图标：`S` + 暖绯红横贯删除线。
fn draw_markup_strike_icon(pixmap: &mut Pixmap, r: SelRect, p: &Palette, ui: Ui) {
    let cx = r.x as f32 + r.w as f32 * 0.5;
    let cy = r.y as f32 + r.h as f32 * 0.5;
    let s = ui.f(1.0);

    let mut s_pb = PathBuilder::new();
    s_pb.move_to(cx + 2.8 * s, cy - 3.4 * s);
    s_pb.cubic_to(
        cx + 2.2 * s,
        cy - 5.4 * s,
        cx - 2.8 * s,
        cy - 5.4 * s,
        cx - 2.8 * s,
        cy - 2.6 * s,
    );
    s_pb.cubic_to(
        cx - 2.8 * s,
        cy - 0.3 * s,
        cx + 3.1 * s,
        cy - 0.1 * s,
        cx + 3.1 * s,
        cy + 2.6 * s,
    );
    s_pb.cubic_to(
        cx + 3.1 * s,
        cy + 5.4 * s,
        cx - 2.3 * s,
        cy + 5.4 * s,
        cx - 3.0 * s,
        cy + 3.4 * s,
    );
    if let Some(path) = s_pb.finish() {
        let stroke = Stroke {
            width: ui.f(1.45).max(1.2),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        pixmap.stroke_path(&path, &paint_of(p.text), &stroke, Transform::identity(), None);
    }

    let mut strike = PathBuilder::new();
    strike.move_to(cx - 5.8 * s, cy + 0.1 * s);
    strike.line_to(cx + 5.8 * s, cy + 0.1 * s);
    if let Some(path) = strike.finish() {
        let stroke = Stroke {
            width: ui.f(1.75).max(1.45),
            line_cap: LineCap::Round,
            ..Default::default()
        };
        pixmap.stroke_path(
            &path,
            &paint_of([214, 76, 66, 255]),
            &stroke,
            Transform::identity(),
            None,
        );
    }
}

/// 计算浮动操作条在画布中的位置与各按钮命中区（从 `select` 拆出，控制单文件规模）。
pub(crate) fn layout_bar(view: &mut OcrView, host: SelRect, canvas_w: i32, canvas_h: i32, ui: Ui) {
    let viewport = SelRect {
        x: 0,
        y: 0,
        w: canvas_w.max(1),
        h: canvas_h.max(1),
    };
    layout_bar_in_viewport(view, host, viewport, ui);
}

#[derive(Clone, Copy)]
struct BarPiece {
    btn: BarButton,
    label: &'static str,
    width: i32,
}

/// 在指定可见视口 `viewport` 内锚定分裂主按钮浮动操作条与展开菜单：
/// - 竖向超长贴图不会被摆到屏幕底边之外；
/// - 宿主宽度较窄时依次隐藏状态文字、上下文按钮与次级幽灵项，始终保住主按钮与关闭 `×`。
pub(crate) fn layout_bar_in_viewport(view: &mut OcrView, host: SelRect, viewport: SelRect, ui: Ui) {
    if !view.should_render() {
        view.clear_bar_layout();
        return;
    }

    let status_spec = FontSpec::mono(ui.f(11.5));
    let margin = ui.px(8.0);
    let pad_y = ui.px(4.0);
    let vp_left = viewport.x;
    let vp_top = viewport.y;
    let vp_right = viewport.x + viewport.w;
    let vp_bottom = viewport.y + viewport.h;

    // 静默模式无选区且仅展示复制闪现（如快捷全文复制）：只画紧凑提示胶囊，不拦截点击
    if view.quiet && view.selection_span().is_none() {
        let bar_h = ui.px(28.0);
        let pad_x = ui.px(10.0);
        let tw = dwrite::measure(&view.status_text(), &status_spec).0.ceil() as i32;
        let max_w = (viewport.w - margin * 2).max(60);
        let w = (tw + pad_x * 2).min(max_w);
        let min_x = vp_left + margin;
        let max_x = (vp_right - w - margin).max(min_x);
        let x = (host.x + (host.w - w) / 2).clamp(min_x, max_x);
        let min_y = vp_top + pad_y;
        let max_y = (vp_bottom - bar_h - pad_y).max(min_y);
        let y = (host.y + host.h - bar_h - margin).clamp(min_y, max_y);
        view.bar_rect = Some(SelRect { x, y, w, h: bar_h });
        view.primary_group_rect = None;
        view.bar_dividers.clear();
        view.bar_hits.clear();
        view.hover_btn = None;
        view.menu_open = false;
        view.clear_menu_layout();
        view.status_rect = Some(SelRect {
            x: x + pad_x,
            y,
            w: (w - pad_x * 2).max(1),
            h: bar_h,
        });
        return;
    }

    let bar_h = if view.quiet { ui.px(32.0) } else { ui.px(36.0) };
    let btn_h = if view.quiet { ui.px(24.0) } else { ui.px(26.0) };
    let pad_x = ui.px(6.0);
    let gap = ui.px(4.0);
    let markup_gap = ui.px(2.0);
    let div_slot = ui.px(11.0); // 5px + 1px hairline + 5px
    let btn_pad = ui.px(9.0);
    let primary_pad = ui.px(10.0);
    let chevron_w = ui.px(22.0);
    let close_w = btn_h;
    let markup_w = btn_h;
    let btn_spec = FontSpec::ui_medium(ui.f(12.5));

    let cloud_ocr_ready = !view.quiet && crate::translate::cloud_ocr_configured();
    let translate_ready = !view.quiet && crate::translate::available();
    let primary_action = view.resolved_primary();

    let mut primary_piece: Option<BarPiece> = None;
    let mut has_split_menu = false;
    let mut markup_pieces: Vec<BarPiece> = Vec::new();
    let mut quick_ghosts: Vec<BarPiece> = Vec::new();
    let mut ctx_ghosts: Vec<BarPiece> = Vec::new();

    let measure_ghost = |btn: BarButton, lbl: &'static str| BarPiece {
        btn,
        label: lbl,
        width: dwrite::measure(lbl, &btn_spec).0.ceil() as i32 + btn_pad * 2,
    };

    match &view.state {
        OcrState::Loading => {}
        OcrState::Ready(doc) => {
            if !doc.is_empty() && view.selection_span().is_some() {
                for (btn, label) in [
                    (BarButton::MarkupHighlight, "荧光笔"),
                    (BarButton::MarkupWavy, "波浪线"),
                    (BarButton::MarkupUnderline, "下划线"),
                    (BarButton::MarkupStrike, "删除线"),
                ] {
                    markup_pieces.push(BarPiece {
                        btn,
                        label,
                        width: markup_w,
                    });
                }
            }
            if view.quiet {
                if !doc.is_empty() {
                    let lbl = "复制";
                    let w = dwrite::measure(lbl, &btn_spec).0.ceil() as i32 + primary_pad * 2;
                    primary_piece = Some(BarPiece {
                        btn: BarButton::Primary,
                        label: lbl,
                        width: w,
                    });
                }
            } else {
                let can_primary = !doc.is_empty() || cloud_ocr_ready || translate_ready;
                if can_primary {
                    let lbl = if view.selection_span().is_some() {
                        "复制选中"
                    } else {
                        primary_action.label()
                    };
                    let w = dwrite::measure(lbl, &btn_spec).0.ceil() as i32 + primary_pad * 2;
                    primary_piece = Some(BarPiece {
                        btn: BarButton::Primary,
                        label: lbl,
                        width: w,
                    });
                    has_split_menu = true;
                }

                // 中间无边框快捷动作（最多 2 项，绝不与左侧主按钮重复）
                match primary_action {
                    OcrPrimaryAction::CopySmart | OcrPrimaryAction::CopyRaw | OcrPrimaryAction::CopyMarkdown => {
                        if translate_ready {
                            quick_ghosts.push(measure_ghost(BarButton::Translate, "翻译"));
                        }
                        if cloud_ocr_ready {
                            quick_ghosts.push(measure_ghost(BarButton::CloudOcr, "云端 OCR"));
                        }
                    }
                    OcrPrimaryAction::CloudOcr => {
                        if !doc.is_empty() {
                            quick_ghosts.push(measure_ghost(BarButton::Copy, "复制"));
                        }
                        if translate_ready {
                            quick_ghosts.push(measure_ghost(BarButton::Translate, "翻译"));
                        }
                    }
                    OcrPrimaryAction::Translate => {
                        if !doc.is_empty() {
                            quick_ghosts.push(measure_ghost(BarButton::Copy, "复制"));
                        }
                        if cloud_ocr_ready {
                            quick_ghosts.push(measure_ghost(BarButton::CloudOcr, "云端 OCR"));
                        }
                    }
                    OcrPrimaryAction::Formula | OcrPrimaryAction::Document => {
                        if !doc.is_empty() {
                            quick_ghosts.push(measure_ghost(BarButton::Copy, "复制"));
                        }
                        if translate_ready {
                            quick_ghosts.push(measure_ghost(BarButton::Translate, "翻译"));
                        } else if cloud_ocr_ready {
                            quick_ghosts.push(measure_ghost(BarButton::CloudOcr, "云端 OCR"));
                        }
                    }
                }

                // 上下文幽灵按钮（窄宽时优先收缩）
                if view.has_inplace_translation() {
                    ctx_ghosts.push(measure_ghost(BarButton::ToggleInplace, "原文 / 译文"));
                }
                if !doc.is_empty() {
                    if doc.first_url().is_some() {
                        ctx_ghosts.push(measure_ghost(BarButton::OpenUrl, "打开链接"));
                    }
                    if doc.extract_table().is_some() {
                        ctx_ghosts.push(measure_ghost(BarButton::CopyTable, "复制表格"));
                    }
                }
            }
        }
        OcrState::MissingModels(_) => {
            if cloud_ocr_ready {
                let lbl = "云端 OCR";
                primary_piece = Some(BarPiece {
                    btn: BarButton::CloudOcr,
                    label: lbl,
                    width: dwrite::measure(lbl, &btn_spec).0.ceil() as i32 + primary_pad * 2,
                });
            }
            if translate_ready {
                quick_ghosts.push(measure_ghost(BarButton::Translate, "翻译"));
            }
            quick_ghosts.push(measure_ghost(BarButton::OpenModels, "打开模型目录"));
        }
        OcrState::Failed(_) => {
            if cloud_ocr_ready {
                let lbl = "云端 OCR";
                primary_piece = Some(BarPiece {
                    btn: BarButton::CloudOcr,
                    label: lbl,
                    width: dwrite::measure(lbl, &btn_spec).0.ceil() as i32 + primary_pad * 2,
                });
            }
        }
    }

    let status = view.status_text();
    let status_w = if status.is_empty() {
        0
    } else {
        dwrite::measure(&status, &status_spec).0.ceil() as i32 + ui.px(4.0)
    };

    let primary_total_w = primary_piece.map_or(0, |p| p.width + if has_split_menu { chevron_w } else { 0 });
    let markup_group_w = if markup_pieces.is_empty() {
        0
    } else {
        markup_pieces.iter().map(|m| m.width).sum::<i32>() + markup_gap * markup_pieces.len().saturating_sub(1) as i32
    };

    let max_bar_w = (viewport.w - margin * 2).max(80);
    let inner_budget = (max_bar_w - pad_x * 2).max(1);

    // 逐步裁剪以适应窄画布：先隐藏状态文字，再舍弃上下文/次级按钮，极窄时再收起标注组，始终保住主按钮与关闭 `×`
    let (show_status, keep_markup, kept_ghosts) = select_fitting_bar(
        primary_total_w,
        markup_group_w,
        &quick_ghosts,
        &ctx_ghosts,
        status_w,
        close_w,
        inner_budget,
        gap,
        div_slot,
    );

    // 计算最终内容总宽
    let content_w = bar_content_width(
        primary_total_w,
        if keep_markup { markup_group_w } else { 0 },
        &kept_ghosts,
        if show_status { status_w } else { 0 },
        close_w,
        gap,
        div_slot,
    );
    let bar_w = (content_w + pad_x * 2).min(max_bar_w).max(64.min(max_bar_w));

    let min_x = vp_left + margin;
    let max_x = (vp_right - bar_w - margin).max(min_x);
    let x = (host.x + (host.w - bar_w) / 2).clamp(min_x, max_x);
    let min_y = vp_top + pad_y;
    let max_y = (vp_bottom - bar_h - pad_y).max(min_y);
    let below = host.y + host.h + margin;
    let above = host.y - bar_h - margin;
    let y = if below + bar_h <= vp_bottom - pad_y {
        below
    } else if above >= min_y {
        above
    } else {
        (host.y + host.h - bar_h - margin).clamp(min_y, max_y)
    };

    let bar = SelRect {
        x,
        y,
        w: bar_w,
        h: bar_h,
    };
    view.bar_rect = Some(bar);
    view.primary_group_rect = None;
    view.bar_dividers.clear();
    view.bar_hits.clear();
    view.status_rect = None;

    let mut cx = bar.x + pad_x;
    let by = bar.y + (bar_h - btn_h) / 2;
    let right_limit = bar.x + bar.w - pad_x;
    let mut had_group = false;

    // 1) 左侧实心主按钮（含可选分裂 `▾`）
    if let Some(p) = primary_piece {
        let avail_for_primary = (right_limit - cx - close_w - gap).max(24);
        let split_w = if has_split_menu { chevron_w } else { 0 };
        let pw = p.width.min((avail_for_primary - split_w).max(16));
        let p_rect = SelRect {
            x: cx,
            y: by,
            w: pw,
            h: btn_h,
        };
        view.bar_hits.push((p_rect, p.btn, p.label));
        cx += pw;
        if has_split_menu {
            let m_rect = SelRect {
                x: cx,
                y: by,
                w: split_w,
                h: btn_h,
            };
            view.bar_hits.push((m_rect, BarButton::PrimaryMenu, ""));
            view.primary_group_rect = Some(SelRect {
                x: p_rect.x,
                y: by,
                w: pw + split_w,
                h: btn_h,
            });
            cx += split_w;
        } else {
            view.primary_group_rect = Some(p_rect);
        }
        had_group = true;
    }

    // 1b) 选字即时矢量标注图标组（荧光笔 / 波浪线 / 下划线 / 删除线）
    if keep_markup && !markup_pieces.is_empty() {
        if had_group {
            view.bar_dividers.push(cx + div_slot / 2);
            cx += div_slot;
        }
        for (i, m) in markup_pieces.iter().enumerate() {
            if i > 0 {
                cx += markup_gap;
            }
            let r = SelRect {
                x: cx,
                y: by,
                w: m.width,
                h: btn_h,
            };
            view.bar_hits.push((r, m.btn, m.label));
            cx += m.width;
        }
        had_group = true;
    }

    // 2) 中间无边框幽灵快捷项
    if !kept_ghosts.is_empty() {
        if had_group {
            view.bar_dividers.push(cx + div_slot / 2);
            cx += div_slot;
        }
        for (i, g) in kept_ghosts.iter().enumerate() {
            if i > 0 {
                cx += gap;
            }
            let r = SelRect {
                x: cx,
                y: by,
                w: g.width,
                h: btn_h,
            };
            view.bar_hits.push((r, g.btn, g.label));
            cx += g.width;
        }
        had_group = true;
    }

    // 3) 静默等宽状态读数
    if show_status && status_w > 0 {
        if had_group {
            view.bar_dividers.push(cx + div_slot / 2);
            cx += div_slot;
        }
        view.status_rect = Some(SelRect {
            x: cx,
            y: bar.y,
            w: status_w,
            h: bar_h,
        });
        cx += status_w;
        had_group = true;
    }

    // 4) 右侧无边框 `×` 关闭图标
    if had_group {
        if right_limit - cx >= close_w + div_slot {
            view.bar_dividers.push(cx + div_slot / 2);
            cx += div_slot;
        } else {
            cx += gap;
        }
    }
    let close_x = (right_limit - close_w).max(cx);
    view.bar_hits.push((
        SelRect {
            x: close_x,
            y: by,
            w: close_w.min((right_limit - close_x).max(1)),
            h: btn_h,
        },
        BarButton::Close,
        "",
    ));

    // 5) 锚定 `▾` 分裂下拉菜单
    if view.menu_open && has_split_menu {
        layout_dropdown(
            view,
            bar,
            viewport,
            primary_action,
            cloud_ocr_ready,
            translate_ready,
            ui,
        );
    } else {
        view.clear_menu_layout();
    }
}

fn bar_content_width(
    primary_w: i32,
    markup_w: i32,
    ghosts: &[BarPiece],
    status_w: i32,
    close_w: i32,
    gap: i32,
    div_slot: i32,
) -> i32 {
    let mut total = 0i32;
    let mut had_group = false;
    if primary_w > 0 {
        total += primary_w;
        had_group = true;
    }
    if markup_w > 0 {
        if had_group {
            total += div_slot;
        }
        total += markup_w;
        had_group = true;
    }
    if !ghosts.is_empty() {
        if had_group {
            total += div_slot;
        }
        total += ghosts.iter().map(|g| g.width).sum::<i32>() + gap * ghosts.len().saturating_sub(1) as i32;
        had_group = true;
    }
    if status_w > 0 {
        if had_group {
            total += div_slot;
        }
        total += status_w;
        had_group = true;
    }
    if had_group {
        total += div_slot;
    }
    total += close_w;
    total
}

#[allow(clippy::too_many_arguments)]
fn select_fitting_bar(
    primary_w: i32,
    markup_w: i32,
    quick: &[BarPiece],
    ctx: &[BarPiece],
    status_w: i32,
    close_w: i32,
    inner_budget: i32,
    gap: i32,
    div_slot: i32,
) -> (bool, bool, Vec<BarPiece>) {
    let mut all_ghosts = Vec::with_capacity(quick.len() + ctx.len());
    all_ghosts.extend_from_slice(quick);
    all_ghosts.extend_from_slice(ctx);
    let has_markup = markup_w > 0;

    if status_w > 0
        && bar_content_width(primary_w, markup_w, &all_ghosts, status_w, close_w, gap, div_slot) <= inner_budget
    {
        return (true, has_markup, all_ghosts);
    }
    if bar_content_width(primary_w, markup_w, &all_ghosts, 0, close_w, gap, div_slot) <= inner_budget {
        return (false, has_markup, all_ghosts);
    }
    // 依次删掉尾部上下文按钮，再删次级按钮，优先保留选字标注图标组；极窄画布再收起标注组保住主按钮与 `×`
    let mut kept = all_ghosts;
    while !kept.is_empty() && bar_content_width(primary_w, markup_w, &kept, 0, close_w, gap, div_slot) > inner_budget {
        kept.pop();
    }
    if has_markup && bar_content_width(primary_w, markup_w, &kept, 0, close_w, gap, div_slot) > inner_budget {
        return (false, false, kept);
    }
    (false, has_markup, kept)
}

fn layout_dropdown(
    view: &mut OcrView,
    bar: SelRect,
    viewport: SelRect,
    primary_action: OcrPrimaryAction,
    cloud_ocr_ready: bool,
    translate_ready: bool,
    ui: Ui,
) {
    let prev_hover = view.hover_menu;
    view.clear_menu_layout();
    view.hover_menu = prev_hover;

    let (doc_non_empty, has_table) = match &view.state {
        OcrState::Ready(doc) => (!doc.is_empty(), doc.extract_table().is_some()),
        _ => (false, false),
    };

    let mut sec1: Vec<(MenuAction, &'static str, &'static str, bool)> = Vec::new();
    let mut sec_fmt: Vec<(MenuAction, &'static str, &'static str, bool)> = Vec::new();
    if doc_non_empty {
        sec1.push((
            MenuAction::CopySmart,
            "智能排版",
            "1",
            primary_action == OcrPrimaryAction::CopySmart,
        ));
        sec1.push((
            MenuAction::CopyRaw,
            "保留原样",
            "2",
            primary_action == OcrPrimaryAction::CopyRaw,
        ));
        sec1.push((
            MenuAction::CopyMarkdown,
            "Markdown",
            "3",
            primary_action == OcrPrimaryAction::CopyMarkdown,
        ));
        if has_table {
            sec1.push((MenuAction::CopyTable, "表格 TSV", "", false));
        }
        let prefs = tuning::get();
        sec_fmt.push((
            MenuAction::CyclePunctuation,
            prefs.ocr_punctuation.menu_label(),
            "",
            prefs.ocr_punctuation != PunctuationMode::Keep,
        ));
        sec_fmt.push((
            MenuAction::ToggleStripSpaces,
            "去除多余空格",
            "",
            prefs.ocr_strip_spaces,
        ));
    }

    let mut sec2: Vec<(MenuAction, &'static str, &'static str, bool)> = Vec::new();
    if cloud_ocr_ready {
        sec2.push((
            MenuAction::CloudOcr,
            "云端 OCR",
            "C",
            primary_action == OcrPrimaryAction::CloudOcr,
        ));
    }
    if translate_ready {
        sec2.push((
            MenuAction::Translate,
            "翻译",
            "T",
            primary_action == OcrPrimaryAction::Translate,
        ));
        sec2.push((MenuAction::InplaceTranslate, "原位翻译", "I", view.inplace_visible));
        sec2.push((
            MenuAction::Formula,
            "公式 → LaTeX",
            "F",
            primary_action == OcrPrimaryAction::Formula,
        ));
        sec2.push((MenuAction::FormulaOmml, "公式 → Word", "W", false));
        sec2.push((
            MenuAction::Document,
            "文档 → Markdown",
            "D",
            primary_action == OcrPrimaryAction::Document,
        ));
    }

    let sections: Vec<Vec<(MenuAction, &'static str, &'static str, bool)>> =
        [sec1, sec_fmt, sec2].into_iter().filter(|s| !s.is_empty()).collect();
    if sections.is_empty() {
        view.menu_open = false;
        return;
    }

    let label_spec = FontSpec::ui_medium(ui.f(12.5));
    let key_spec = FontSpec::mono(ui.f(11.0));
    let pad = ui.px(5.0);
    let row_h = ui.px(26.0);
    let div_h = ui.px(9.0);
    let left_extra = ui.px(10.0) + ui.px(5.0) + ui.px(8.0);
    let right_extra = ui.px(10.0);
    let key_gap = ui.px(16.0);

    let mut max_row_w = ui.px(168.0);
    for (_, lbl, sc, _) in sections.iter().flatten() {
        let lw = dwrite::measure(lbl, &label_spec).0.ceil() as i32;
        let kw = if sc.is_empty() {
            0
        } else {
            dwrite::measure(sc, &key_spec).0.ceil() as i32 + key_gap
        };
        max_row_w = max_row_w.max(left_extra + lw + kw + right_extra);
    }

    let div_count = sections.len().saturating_sub(1) as i32;
    let total_rows = sections.iter().map(Vec::len).sum::<usize>() as i32;
    let menu_w = (max_row_w + pad * 2).min((viewport.w - ui.px(12.0)).max(120));
    let menu_h = pad * 2 + total_rows * row_h + div_count * div_h;

    let margin = ui.px(6.0);
    let min_x = viewport.x + margin;
    let max_x = (viewport.x + viewport.w - menu_w - margin).max(min_x);
    let anchor_x = view.primary_group_rect.map_or(bar.x, |r| r.x);
    let mx = anchor_x.clamp(min_x, max_x);

    let below_y = bar.y + bar.h + margin;
    let above_y = bar.y - menu_h - margin;
    let min_y = viewport.y + ui.px(4.0);
    let max_y = (viewport.y + viewport.h - menu_h - ui.px(4.0)).max(min_y);
    let my = if below_y + menu_h <= viewport.y + viewport.h - ui.px(4.0) {
        below_y
    } else if above_y >= min_y {
        above_y
    } else {
        below_y.clamp(min_y, max_y)
    };

    view.menu_rect = Some(SelRect {
        x: mx,
        y: my,
        w: menu_w,
        h: menu_h,
    });

    let mut cy = my + pad;
    let item_w = (menu_w - pad * 2).max(1);
    for (si, section) in sections.into_iter().enumerate() {
        if si > 0 {
            view.menu_dividers.push(cy + div_h / 2);
            cy += div_h;
        }
        for (action, label, shortcut, active) in section {
            view.menu_hits.push(MenuItemHit {
                rect: SelRect {
                    x: mx + pad,
                    y: cy,
                    w: item_w,
                    h: row_h,
                },
                action,
                label,
                shortcut,
                active,
            });
            cy += row_h;
        }
    }
}

fn map_box(b: [f32; 4], origin: (f32, f32), scale: f32) -> SelRect {
    let x0 = (origin.0 + b[0] * scale).floor() as i32;
    let y0 = (origin.1 + b[1] * scale).floor() as i32;
    let x1 = (origin.0 + b[2] * scale).ceil() as i32;
    let y1 = (origin.1 + b[3] * scale).ceil() as i32;
    SelRect {
        x: x0,
        y: y0,
        w: (x1 - x0).max(2),
        h: (y1 - y0).max(2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::layout::reconstruct;
    use crate::ocr::rapid::build_char_boxes_weighted;
    use crate::ocr::select::OCR_GLOBAL_TEST_LOCK;
    use crate::ocr::{OcrLine, OcrOutcome};
    use crate::settings::tuning::{self, Tuning};
    use crate::translate::{CloudOcrConfig, CloudOcrEngine, TranslateConfig};

    fn sample_doc() -> OcrDocument {
        let bbox = [10.0, 10.0, 120.0, 32.0];
        let line = OcrLine {
            text: "测试文本".into(),
            quad: [[10.0, 10.0], [120.0, 10.0], [120.0, 32.0], [10.0, 32.0]],
            bbox,
            chars: build_char_boxes_weighted("测试文本", bbox),
            score: 0.99,
            same_row_as_prev: false,
            row_gap_px: 0.0,
            paragraph: 0,
        };
        reconstruct(vec![line], vec![], "PP-OCRv5".into(), 18, 200, 6000)
    }

    fn rich_doc() -> OcrDocument {
        let mk = |text: &str, bbox: [f32; 4]| OcrLine {
            text: text.into(),
            quad: [
                [bbox[0], bbox[1]],
                [bbox[2], bbox[1]],
                [bbox[2], bbox[3]],
                [bbox[0], bbox[3]],
            ],
            bbox,
            chars: build_char_boxes_weighted(text, bbox),
            score: 0.99,
            same_row_as_prev: false,
            row_gap_px: 0.0,
            paragraph: 0,
        };
        reconstruct(
            vec![
                mk("Loupe 视觉排版", [20.0, 20.0, 180.0, 42.0]),
                mk("极简分裂主按钮设计", [20.0, 50.0, 220.0, 72.0]),
                mk("支持排版、原样与 Markdown", [20.0, 80.0, 250.0, 102.0]),
                mk("https://loupe.example.com", [20.0, 110.0, 240.0, 132.0]),
            ],
            vec![],
            "PP-OCRv5".into(),
            18,
            400,
            180,
        )
    }

    #[test]
    fn narrow_host_preserves_primary_and_close_buttons() {
        let _g = OCR_GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        tuning::set(Tuning::default());
        let mut view = OcrView::loading();
        view.apply_outcome(OcrOutcome::Ready(sample_doc()));
        let host = SelRect {
            x: 8,
            y: 8,
            w: 150,
            h: 300,
        };
        let viewport = SelRect {
            x: 0,
            y: 0,
            w: 166,
            h: 400,
        };
        layout_bar_in_viewport(&mut view, host, viewport, Ui::from_dpi(96));
        let btns: Vec<BarButton> = view.bar_hits.iter().map(|(_, b, _)| *b).collect();
        assert!(btns.contains(&BarButton::Primary), "窄画布应保住主按钮：{btns:?}");
        assert!(btns.contains(&BarButton::Close), "窄画布绝不能丢掉关闭按钮：{btns:?}");
        let bar = view.bar_rect.expect("应有操作条矩形");
        for (r, _, _) in &view.bar_hits {
            assert!(
                r.x >= bar.x && r.x + r.w <= bar.x + bar.w,
                "按钮越界：{r:?} not in {bar:?}"
            );
        }
    }

    #[test]
    fn no_duplicate_ghost_buttons_for_any_primary_action() {
        let _g = OCR_GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tr = TranslateConfig {
            model: "gpt-4o-mini".into(),
            ..Default::default()
        };
        crate::translate::set_config(&tr);
        let cloud = CloudOcrConfig {
            engine: CloudOcrEngine::VisionLlm,
            ..Default::default()
        };
        crate::translate::set_cloud_ocr_config(&cloud);

        let host = SelRect {
            x: 40,
            y: 40,
            w: 600,
            h: 200,
        };
        let viewport = SelRect {
            x: 0,
            y: 0,
            w: 900,
            h: 600,
        };

        for primary in [
            OcrPrimaryAction::CopySmart,
            OcrPrimaryAction::CopyRaw,
            OcrPrimaryAction::CopyMarkdown,
            OcrPrimaryAction::CloudOcr,
            OcrPrimaryAction::Translate,
            OcrPrimaryAction::Formula,
            OcrPrimaryAction::Document,
        ] {
            let t = Tuning {
                ocr_primary_action: Some(primary),
                ..Default::default()
            };
            tuning::set(t);
            let mut view = OcrView::loading();
            view.apply_outcome(OcrOutcome::Ready(sample_doc()));
            layout_bar_in_viewport(&mut view, host, viewport, Ui::from_dpi(96));

            let ghosts: Vec<BarButton> = view
                .bar_hits
                .iter()
                .map(|(_, b, _)| *b)
                .filter(|b| !matches!(b, BarButton::Primary | BarButton::PrimaryMenu | BarButton::Close))
                .collect();
            assert!(ghosts.len() <= 2, "{primary:?} 中间快捷项过多：{ghosts:?}");
            match primary {
                OcrPrimaryAction::CopySmart | OcrPrimaryAction::CopyRaw | OcrPrimaryAction::CopyMarkdown => {
                    assert!(!ghosts.contains(&BarButton::Copy));
                }
                OcrPrimaryAction::CloudOcr => assert!(!ghosts.contains(&BarButton::CloudOcr)),
                OcrPrimaryAction::Translate => assert!(!ghosts.contains(&BarButton::Translate)),
                OcrPrimaryAction::Formula => assert!(!ghosts.contains(&BarButton::Formula)),
                OcrPrimaryAction::Document => assert!(!ghosts.contains(&BarButton::Document)),
            }
        }

        tuning::set(Tuning::default());
        crate::translate::set_config(&TranslateConfig::default());
        crate::translate::set_cloud_ocr_config(&CloudOcrConfig::default());
    }

    #[test]
    fn split_dropdown_layout_clamps_inside_viewport_and_selects_items() {
        let _g = OCR_GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        tuning::set(Tuning::default());
        let tr = TranslateConfig {
            model: "gpt-4o-mini".into(),
            ..Default::default()
        };
        crate::translate::set_config(&tr);
        let cloud = CloudOcrConfig {
            engine: CloudOcrEngine::VisionLlm,
            ..Default::default()
        };
        crate::translate::set_cloud_ocr_config(&cloud);

        let mut view = OcrView::loading();
        view.apply_outcome(OcrOutcome::Ready(rich_doc()));
        view.menu_open = true;
        let host = SelRect {
            x: 40,
            y: 300,
            w: 420,
            h: 160,
        };
        let viewport = SelRect {
            x: 0,
            y: 0,
            w: 680,
            h: 520,
        };
        layout_bar_in_viewport(&mut view, host, viewport, Ui::from_dpi(96));
        let menu = view.menu_rect.expect("展开后应有下拉菜单矩形");
        assert!(menu.x >= viewport.x && menu.x + menu.w <= viewport.x + viewport.w);
        assert!(menu.y >= viewport.y && menu.y + menu.h <= viewport.y + viewport.h);
        assert_eq!(
            view.menu_dividers.len(),
            2,
            "复制格式、排版选项与模型动作之间应有 2 条细分隔线"
        );
        assert_eq!(
            view.menu_hits.len(),
            11,
            "应含 3 项复制格式 + 2 项排版选项 + 6 项模型动作"
        );
        // 核验「公式 → Word」紧跟在「公式 → LaTeX」正下方，且包含「原位翻译」
        let f_idx = view
            .menu_hits
            .iter()
            .position(|m| m.action == MenuAction::Formula)
            .expect("应含公式 -> LaTeX");
        assert_eq!(
            view.menu_hits.get(f_idx + 1).map(|m| (m.action, m.label)),
            Some((MenuAction::FormulaOmml, "公式 → Word")),
            "公式 -> Word 应紧排在公式 -> LaTeX 正下方"
        );
        assert!(
            view.menu_hits.iter().any(|m| m.action == MenuAction::InplaceTranslate),
            "下拉菜单应包含原位翻译入口"
        );
        // 未开启原位翻译时，静息操作条不显示「原文 / 译文」胶囊；生成译文后才出现
        assert!(!view.bar_hits.iter().any(|(_, b, _)| *b == BarButton::ToggleInplace));
        view.set_inplace_translation(Pixmap::new(8, 8).unwrap());
        layout_bar_in_viewport(&mut view, host, viewport, Ui::from_dpi(96));
        assert!(
            view.bar_hits
                .iter()
                .any(|(_, b, lbl)| *b == BarButton::ToggleInplace && *lbl == "原文 / 译文")
        );
        // 点击「原文 / 译文」瞬切不产生额外请求
        let tog = view
            .bar_hits
            .iter()
            .find(|(_, b, _)| *b == BarButton::ToggleInplace)
            .unwrap()
            .0;
        view.menu_open = false;
        assert!(view.inplace_visible);
        assert_eq!(
            view.on_lbutton_down(tog.x + 6, tog.y + 6, (40.0, 300.0), 1.0),
            crate::ocr::select::SelectEvent::Redraw
        );
        assert!(!view.inplace_visible);
        view.menu_open = true;
        layout_bar_in_viewport(&mut view, host, viewport, Ui::from_dpi(96));

        // 点击「标点：原样」与「去除多余空格」原地更新偏好且保持菜单展开
        let punct_hit = view
            .menu_hits
            .iter()
            .find(|m| m.action == MenuAction::CyclePunctuation)
            .expect("菜单应含标点切换项")
            .rect;
        assert_eq!(
            view.on_lbutton_down(punct_hit.x + 12, punct_hit.y + 12, (40.0, 300.0), 1.0),
            crate::ocr::select::SelectEvent::Redraw
        );
        assert!(view.menu_open);
        assert_eq!(tuning::get().ocr_punctuation, PunctuationMode::HalfWidth);

        let space_hit = view
            .menu_hits
            .iter()
            .find(|m| m.action == MenuAction::ToggleStripSpaces)
            .expect("菜单应含去空格开关")
            .rect;
        assert_eq!(
            view.on_lbutton_down(space_hit.x + 12, space_hit.y + 12, (40.0, 300.0), 1.0),
            crate::ocr::select::SelectEvent::Redraw
        );
        assert!(view.menu_open);
        assert!(tuning::get().ocr_strip_spaces);

        // 点击「翻译」菜单项应记住翻译为主按钮并关闭菜单
        let tr_hit = view
            .menu_hits
            .iter()
            .find(|m| m.action == MenuAction::Translate)
            .expect("菜单应含翻译项")
            .rect;
        let ev = view.on_lbutton_down(tr_hit.x + 12, tr_hit.y + 12, (40.0, 300.0), 1.0);
        assert!(matches!(ev, crate::ocr::select::SelectEvent::Translate(_)));
        assert!(!view.menu_open);
        assert_eq!(
            tuning::get().effective_ocr_primary_action(),
            OcrPrimaryAction::Translate
        );

        tuning::set(Tuning::default());
        crate::translate::set_config(&TranslateConfig::default());
        crate::translate::set_cloud_ocr_config(&CloudOcrConfig::default());
    }

    #[test]
    fn tall_viewport_clamps_bar_and_quiet_flash_inside_visible_region() {
        let _g = OCR_GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        tuning::set(Tuning::default());
        // 模拟 6000px 高贴图上滚了 2000px，屏幕可见区落在客户区 y = 2000..3040
        let viewport = SelRect {
            x: 0,
            y: 2000,
            w: 800,
            h: 1040,
        };
        let visible_host = SelRect {
            x: 8,
            y: 2000,
            w: 784,
            h: 1040,
        };
        let ui = Ui::from_dpi(96);

        let mut explicit = OcrView::loading();
        explicit.apply_outcome(OcrOutcome::Ready(sample_doc()));
        layout_bar_in_viewport(&mut explicit, visible_host, viewport, ui);
        let bar = explicit.bar_rect.expect("显式模式应有操作条");
        assert!(
            bar.y >= viewport.y && bar.y + bar.h <= viewport.y + viewport.h,
            "显式操作条跑出可见视口：{bar:?}"
        );

        let mut quiet = OcrView::loading_quiet();
        quiet.apply_outcome(OcrOutcome::Ready(sample_doc()));
        quiet.set_flash("已复制 4 字".into());
        layout_bar_in_viewport(&mut quiet, visible_host, viewport, ui);
        let pill = quiet.bar_rect.expect("静默复制闪现应有胶囊");
        assert!(
            pill.y >= viewport.y && pill.y + pill.h <= viewport.y + viewport.h,
            "静默闪现胶囊跑出可见视口：{pill:?}"
        );
    }

    #[test]
    fn selection_exposes_four_markup_buttons_without_overlap_and_clamps_narrow_hosts() {
        let _g = OCR_GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        tuning::set(Tuning::default());
        let ui = Ui::from_dpi(96);
        let wide_host = SelRect {
            x: 40,
            y: 40,
            w: 500,
            h: 200,
        };
        let wide_vp = SelRect {
            x: 0,
            y: 0,
            w: 800,
            h: 600,
        };

        for quiet in [false, true] {
            let mut view = if quiet {
                OcrView::loading_quiet()
            } else {
                OcrView::loading()
            };
            view.apply_outcome(OcrOutcome::Ready(rich_doc()));

            // 无选区时不显示 4 枚标注图标按钮
            layout_bar_in_viewport(&mut view, wide_host, wide_vp, ui);
            assert!(
                !view.bar_hits.iter().any(|(_, b, _)| matches!(
                    b,
                    BarButton::MarkupHighlight
                        | BarButton::MarkupWavy
                        | BarButton::MarkupUnderline
                        | BarButton::MarkupStrike
                )),
                "无选区不应显示标注图标（quiet={quiet}）"
            );

            // 有选区时静默与显式双模式都应呈现 4 枚标注图标，位于主按钮之后且绝不重叠越界
            view.anchor = Some(crate::ocr::layout::CharPos { line: 0, ch: 0 });
            view.cursor = Some(crate::ocr::layout::CharPos { line: 0, ch: 5 });
            layout_bar_in_viewport(&mut view, wide_host, wide_vp, ui);

            let bar = view.bar_rect.expect("应有浮动操作条");
            let btns: Vec<BarButton> = view.bar_hits.iter().map(|(_, b, _)| *b).collect();
            for expected in [
                BarButton::Primary,
                BarButton::MarkupHighlight,
                BarButton::MarkupWavy,
                BarButton::MarkupUnderline,
                BarButton::MarkupStrike,
                BarButton::Close,
            ] {
                assert!(btns.contains(&expected), "quiet={quiet} 缺少 {expected:?}: {btns:?}");
            }
            for (i, (r, _, _)) in view.bar_hits.iter().enumerate() {
                assert!(
                    r.x >= bar.x && r.x + r.w <= bar.x + bar.w && r.y >= bar.y && r.y + r.h <= bar.y + bar.h,
                    "按钮越界：{r:?} not in {bar:?}"
                );
                for (j, (other, _, _)) in view.bar_hits.iter().enumerate() {
                    if i != j {
                        let overlap = r.x < other.x + other.w
                            && other.x < r.x + r.w
                            && r.y < other.y + other.h
                            && other.y < r.y + r.h;
                        assert!(!overlap, "按钮重叠：{r:?} vs {other:?}");
                    }
                }
            }

            // 极窄视口下仍保证不越界、不重叠，且始终保住主按钮与关闭按钮
            let narrow_host = SelRect {
                x: 8,
                y: 8,
                w: 150,
                h: 200,
            };
            let narrow_vp = SelRect {
                x: 0,
                y: 0,
                w: 166,
                h: 320,
            };
            layout_bar_in_viewport(&mut view, narrow_host, narrow_vp, ui);
            let nbar = view.bar_rect.expect("极窄视口应有操作条");
            let nbtns: Vec<BarButton> = view.bar_hits.iter().map(|(_, b, _)| *b).collect();
            assert!(nbtns.contains(&BarButton::Primary));
            assert!(nbtns.contains(&BarButton::Close));
            for (i, (r, _, _)) in view.bar_hits.iter().enumerate() {
                assert!(r.x >= nbar.x && r.x + r.w <= nbar.x + nbar.w);
                for (j, (other, _, _)) in view.bar_hits.iter().enumerate() {
                    if i != j {
                        assert!(r.x + r.w <= other.x || other.x + other.w <= r.x);
                    }
                }
            }
        }
    }

    /// 视觉验收：`cargo test ocr_bar_visual_dump -- --ignored --nocapture`
    /// 输出浅色与深色两张 2 合 1 拼图（静息分裂主按钮操作条 + 展开 `▾` 下拉菜单态）至 `%TEMP%\loupe-visual-qa\`。
    #[test]
    #[ignore]
    fn ocr_bar_visual_dump() {
        let _g = OCR_GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        tuning::set(Tuning::default());
        let tr = TranslateConfig {
            model: "gpt-4o-mini".into(),
            ..Default::default()
        };
        crate::translate::set_config(&tr);
        let cloud = CloudOcrConfig {
            engine: CloudOcrEngine::VisionLlm,
            ..Default::default()
        };
        crate::translate::set_cloud_ocr_config(&cloud);

        let dir = std::env::temp_dir().join("loupe-visual-qa");
        std::fs::create_dir_all(&dir).expect("创建视觉验收目录");

        let ui = Ui::from_dpi(96);
        let w = 680u32;
        let h = 540u32;

        for (tname, theme) in [
            ("light", crate::theme::Theme::Light),
            ("dark", crate::theme::Theme::Dark),
        ] {
            let p = crate::theme::palette(theme);
            let mut sheet = Pixmap::new(w, h).expect("画布");
            let mat = match theme {
                crate::theme::Theme::Light => tiny_skia::Color::from_rgba8(232, 228, 220, 255),
                crate::theme::Theme::Dark => tiny_skia::Color::from_rgba8(24, 24, 22, 255),
            };
            sheet.fill(mat);

            // 上半：静息态分裂主按钮浮动条（含 1 项悬停态示意）
            let mut rest_view = OcrView::loading();
            rest_view.apply_outcome(OcrOutcome::Ready(rich_doc()));
            rest_view.hover_btn = Some(BarButton::Translate);
            let top_host = SelRect {
                x: 40,
                y: 16,
                w: 600,
                h: 24,
            };
            let top_vp = SelRect {
                x: 0,
                y: 0,
                w: w as i32,
                h: 120,
            };
            layout_bar_in_viewport(&mut rest_view, top_host, top_vp, ui);
            if let Some(bar) = rest_view.bar_rect {
                draw_bar(&mut sheet, &rest_view, bar, p, ui);
            }

            // 下半：展开 `▾` 分裂下拉菜单态
            let mut open_view = OcrView::loading();
            open_view.apply_outcome(OcrOutcome::Ready(rich_doc()));
            open_view.menu_open = true;
            open_view.hover_menu = Some(MenuAction::CloudOcr);
            let bot_host = SelRect {
                x: 40,
                y: 112,
                w: 600,
                h: 24,
            };
            let bot_vp = SelRect {
                x: 0,
                y: 100,
                w: w as i32,
                h: (h - 100) as i32,
            };
            layout_bar_in_viewport(&mut open_view, bot_host, bot_vp, ui);
            if let Some(bar) = open_view.bar_rect {
                draw_bar(&mut sheet, &open_view, bar, p, ui);
            }
            if let Some(menu) = open_view.menu_rect {
                draw_dropdown(&mut sheet, &open_view, menu, p, ui);
            }

            let path = dir.join(format!("loupe-ocr-bar-{tname}.png"));
            std::fs::write(&path, sheet.encode_png().expect("png")).expect("写入 OCR 条验收图");
            eprintln!("已输出 {path:?}");
        }

        tuning::set(Tuning::default());
        crate::translate::set_config(&TranslateConfig::default());
        crate::translate::set_cloud_ocr_config(&CloudOcrConfig::default());
    }
}
