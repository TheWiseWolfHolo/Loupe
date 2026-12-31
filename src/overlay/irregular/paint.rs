// SPDX-License-Identifier: GPL-3.0-only
use super::*;

/// 仅在 `mask` 覆盖区域内把 `original` 抗锯齿混合到 `display`（`display` 外部保持 `dimmed`）。
pub(in crate::overlay) fn blit_masked_region(
    display: &mut Pixmap,
    original: &Pixmap,
    dimmed: &Pixmap,
    overlap: SelRect,
    mask: &IrregularMask,
) {
    if overlap.w <= 0 || overlap.h <= 0 {
        return;
    }
    match mask {
        IrregularMask::Windows(rects) => {
            for r in rects {
                if let Some(part) = intersect_rect(overlap, *r) {
                    blit_region(display, original, part);
                }
            }
        }
        IrregularMask::Polygon(pts) => {
            let Some(m) = build_polygon_mask(
                pts,
                overlap.w as u32,
                overlap.h as u32,
                overlap.x as f32,
                overlap.y as f32,
            ) else {
                return;
            };
            blend_with_mask(display, original, dimmed, overlap, m.data());
        }
    }
}

/// 聚光或鼠标指针合成到 `display` 后，将掩码外部重新恢复为 `dimmed`（含边界抗锯齿平滑）。
pub(in crate::overlay) fn reapply_dim_outside_mask(
    display: &mut Pixmap,
    dimmed: &Pixmap,
    overlap: SelRect,
    mask: &IrregularMask,
) {
    if overlap.w <= 0 || overlap.h <= 0 {
        return;
    }
    let (ow, oh) = (overlap.w as usize, overlap.h as usize);
    let stride = display.width() as usize;
    match mask {
        IrregularMask::Polygon(pts) => {
            let Some(m) = build_polygon_mask(
                pts,
                overlap.w as u32,
                overlap.h as u32,
                overlap.x as f32,
                overlap.y as f32,
            ) else {
                blit_region(display, dimmed, overlap);
                return;
            };
            let mask_data = m.data();
            let dim_data = dimmed.data();
            let dst_data = display.data_mut();
            for ly in 0..oh {
                let gy = overlap.y as usize + ly;
                let row_off = (gy * stride + overlap.x as usize) * 4;
                let m_row = ly * ow;
                for lx in 0..ow {
                    let cov = mask_data[m_row + lx] as u32;
                    if cov == 255 {
                        continue;
                    }
                    let o = row_off + lx * 4;
                    if cov == 0 {
                        dst_data[o..o + 4].copy_from_slice(&dim_data[o..o + 4]);
                    } else {
                        let inv = 255 - cov;
                        dst_data[o] = ((dst_data[o] as u32 * cov + dim_data[o] as u32 * inv + 127) / 255) as u8;
                        dst_data[o + 1] =
                            ((dst_data[o + 1] as u32 * cov + dim_data[o + 1] as u32 * inv + 127) / 255) as u8;
                        dst_data[o + 2] =
                            ((dst_data[o + 2] as u32 * cov + dim_data[o + 2] as u32 * inv + 127) / 255) as u8;
                        dst_data[o + 3] = 255;
                    }
                }
            }
        }
        IrregularMask::Windows(rects) => {
            let mut keep = vec![0u8; ow * oh];
            for r in rects {
                if let Some(part) = intersect_rect(overlap, *r) {
                    let lx0 = (part.x - overlap.x) as usize;
                    let ly0 = (part.y - overlap.y) as usize;
                    let lx1 = lx0 + part.w as usize;
                    let ly1 = ly0 + part.h as usize;
                    for y in ly0..ly1 {
                        keep[y * ow + lx0..y * ow + lx1].fill(255);
                    }
                }
            }
            let dim_data = dimmed.data();
            let dst_data = display.data_mut();
            for ly in 0..oh {
                let gy = overlap.y as usize + ly;
                let row_off = (gy * stride + overlap.x as usize) * 4;
                let m_row = ly * ow;
                for lx in 0..ow {
                    if keep[m_row + lx] == 0 {
                        let o = row_off + lx * 4;
                        dst_data[o..o + 4].copy_from_slice(&dim_data[o..o + 4]);
                    }
                }
            }
        }
    }
}

pub(super) fn blend_with_mask(
    display: &mut Pixmap,
    original: &Pixmap,
    dimmed: &Pixmap,
    overlap: SelRect,
    mask_data: &[u8],
) {
    let (ow, oh) = (overlap.w as usize, overlap.h as usize);
    let stride = display.width() as usize;
    let orig_data = original.data();
    let dim_data = dimmed.data();
    let dst_data = display.data_mut();
    for ly in 0..oh {
        let gy = overlap.y as usize + ly;
        let row_off = (gy * stride + overlap.x as usize) * 4;
        let m_row = ly * ow;
        for lx in 0..ow {
            let cov = mask_data[m_row + lx] as u32;
            if cov == 0 {
                continue;
            }
            let o = row_off + lx * 4;
            if cov == 255 {
                dst_data[o..o + 4].copy_from_slice(&orig_data[o..o + 4]);
            } else {
                let inv = 255 - cov;
                dst_data[o] = ((orig_data[o] as u32 * cov + dim_data[o] as u32 * inv + 127) / 255) as u8;
                dst_data[o + 1] = ((orig_data[o + 1] as u32 * cov + dim_data[o + 1] as u32 * inv + 127) / 255) as u8;
                dst_data[o + 2] = ((orig_data[o + 2] as u32 * cov + dim_data[o + 2] as u32 * inv + 127) / 255) as u8;
                dst_data[o + 3] = 255;
            }
        }
    }
}

/// 在 `display` 上绘制已确认不规则掩码的轮廓线（暖象牙衬边 + 2px 陶土实线）。
pub(in crate::overlay) fn draw_confirmed_mask_outline(pixmap: &mut Pixmap, mask: &IrregularMask, ui: Ui) {
    match mask {
        IrregularMask::Polygon(pts) => {
            if let Some(path) = polygon_path(pts, 0.0, 0.0, true) {
                stroke_terracotta_contour(pixmap, &path, ui);
            }
        }
        IrregularMask::Windows(rects) => {
            for &r in rects {
                draw_window_outline(pixmap, r, ui);
            }
        }
    }
}

/// 自由套索拖拽中：实时高亮内部预览区域。
pub(in crate::overlay) fn shade_lasso_preview(
    display: &mut Pixmap,
    original: &Pixmap,
    dimmed: &Pixmap,
    region: SelRect,
    pts: &[(f32, f32)],
) {
    if pts.len() < 3 {
        return;
    }
    let Some(bounds) = points_dirty_rect(pts, None, 2) else {
        return;
    };
    let Some(overlap) = intersect_rect(region, bounds) else {
        return;
    };
    if let Some(mask) = build_polygon_mask(
        pts,
        overlap.w as u32,
        overlap.h as u32,
        overlap.x as f32,
        overlap.y as f32,
    ) {
        blend_with_mask(display, original, dimmed, overlap, mask.data());
    }
}

/// 自由套索拖拽中：绘制实时套索轨迹、起点圆点与虚线闭合回线。
pub(in crate::overlay) fn draw_lasso_preview(pixmap: &mut Pixmap, pts: &[(f32, f32)], ui: Ui) {
    if pts.is_empty() {
        return;
    }
    if pts.len() >= 2
        && let Some(open_path) = polygon_path(pts, 0.0, 0.0, false)
    {
        stroke_terracotta_contour(pixmap, &open_path, ui);
    }
    if pts.len() >= 3 {
        let mut close_pb = PathBuilder::new();
        let last = pts[pts.len() - 1];
        let first = pts[0];
        close_pb.move_to(last.0, last.1);
        close_pb.line_to(first.0, first.1);
        if let Some(close_path) = close_pb.finish() {
            let mut paint = paint_of([ACCENT[0], ACCENT[1], ACCENT[2], 195]);
            paint.anti_alias = true;
            let stroke = Stroke {
                width: ui.f(1.6),
                line_cap: LineCap::Round,
                dash: StrokeDash::new(vec![ui.f(5.0), ui.f(4.0)], 0.0),
                ..Default::default()
            };
            pixmap.stroke_path(&close_path, &paint, &stroke, Transform::identity(), None);
        }
    }
    draw_vertex_dot(pixmap, pts[0], false, ui);
}

/// 多边形点选中：实时高亮当前顶点与光标构成的预览区域。
pub(in crate::overlay) fn shade_polygon_preview(
    display: &mut Pixmap,
    original: &Pixmap,
    dimmed: &Pixmap,
    region: SelRect,
    pts: &[(f32, f32)],
    hover: Option<(f32, f32)>,
    ui: Ui,
) {
    let mut temp = Vec::with_capacity(pts.len() + 1);
    temp.extend_from_slice(pts);
    if let Some(h) = hover
        && !near_polygon_start(pts, h, ui.f(POLYGON_CLOSE_RADIUS))
    {
        temp.push(h);
    }
    if temp.len() < 3 {
        return;
    }
    let Some(bounds) = points_dirty_rect(&temp, None, 2) else {
        return;
    };
    let Some(overlap) = intersect_rect(region, bounds) else {
        return;
    };
    if let Some(mask) = build_polygon_mask(
        &temp,
        overlap.w as u32,
        overlap.h as u32,
        overlap.x as f32,
        overlap.y as f32,
    ) {
        blend_with_mask(display, original, dimmed, overlap, mask.data());
    }
}

/// 多边形点选中：绘制已确认折边、光标橡皮筋预览线、顶点圆点与起点闭合吸附环。
pub(in crate::overlay) fn draw_polygon_preview(
    pixmap: &mut Pixmap,
    pts: &[(f32, f32)],
    hover: Option<(f32, f32)>,
    ui: Ui,
) {
    if pts.is_empty() {
        return;
    }
    if pts.len() >= 2
        && let Some(path) = polygon_path(pts, 0.0, 0.0, false)
    {
        stroke_terracotta_contour(pixmap, &path, ui);
    }
    let snap_close = hover.is_some_and(|h| near_polygon_start(pts, h, ui.f(POLYGON_CLOSE_RADIUS)));
    if let Some(h) = hover {
        let target = if snap_close { pts[0] } else { h };
        let last = pts[pts.len() - 1];
        let mut pb = PathBuilder::new();
        pb.move_to(last.0, last.1);
        pb.line_to(target.0, target.1);
        if let Some(line) = pb.finish() {
            let mut halo = paint_of([250, 249, 245, 160]);
            halo.anti_alias = true;
            let halo_stroke = Stroke {
                width: ui.f(3.0),
                line_cap: LineCap::Round,
                ..Default::default()
            };
            pixmap.stroke_path(&line, &halo, &halo_stroke, Transform::identity(), None);

            let mut paint = paint_of([ACCENT[0], ACCENT[1], ACCENT[2], 235]);
            paint.anti_alias = true;
            let stroke = Stroke {
                width: ui.f(1.8),
                line_cap: LineCap::Round,
                dash: if snap_close {
                    None
                } else {
                    StrokeDash::new(vec![ui.f(6.0), ui.f(4.0)], 0.0)
                },
                ..Default::default()
            };
            pixmap.stroke_path(&line, &paint, &stroke, Transform::identity(), None);
        }
    }
    for (idx, &pt) in pts.iter().enumerate() {
        draw_vertex_dot(pixmap, pt, idx == 0 && snap_close, ui);
    }
}

/// 多窗口预选态：将被选中的全部窗口恢复全亮原图。
pub(in crate::overlay) fn shade_multi_windows(
    display: &mut Pixmap,
    original: &Pixmap,
    region: SelRect,
    windows: &[(isize, SelRect)],
) {
    for &(_, rect) in windows {
        if let Some(part) = intersect_rect(region, rect) {
            blit_region(display, original, part);
        }
    }
}

/// 多窗口预选态：绘制每个已选窗口的 2px 陶土边框与左上角编号圆形徽标（`1`, `2`, `3`...）。
pub(in crate::overlay) fn draw_multi_windows(
    pixmap: &mut Pixmap,
    region: SelRect,
    windows: &[(isize, SelRect)],
    ui: Ui,
) {
    let badge_pad = ui.px(28.0);
    for (idx, &(_, rect)) in windows.iter().enumerate() {
        if intersect_rect(expand_rect(rect, badge_pad), region).is_some() {
            draw_window_outline(pixmap, rect, ui);
            draw_window_number_badge(pixmap, rect, idx + 1, ui);
        }
    }
}

/// 绘制单个窗口的 2px 陶土轮廓与内侧暖象牙细边。
pub(in crate::overlay) fn draw_window_outline(pixmap: &mut Pixmap, rect: SelRect, ui: Ui) {
    let line = ui.f(2.0);
    let Some(r) = Rect::from_xywh(
        rect.x as f32 + 0.5,
        rect.y as f32 + 0.5,
        (rect.w as f32 - 1.0).max(1.0),
        (rect.h as f32 - 1.0).max(1.0),
    ) else {
        return;
    };
    let mut pb = PathBuilder::new();
    pb.push_rect(r);
    if let Some(path) = pb.finish() {
        let mut paint = paint_of([ACCENT[0], ACCENT[1], ACCENT[2], 255]);
        paint.anti_alias = true;
        let stroke = Stroke {
            width: line,
            ..Default::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
    if let Some(inner) = Rect::from_xywh(
        rect.x as f32 + line * 0.75,
        rect.y as f32 + line * 0.75,
        (rect.w as f32 - line * 1.5).max(1.0),
        (rect.h as f32 - line * 1.5).max(1.0),
    ) {
        let mut inner_pb = PathBuilder::new();
        inner_pb.push_rect(inner);
        if let Some(path) = inner_pb.finish() {
            let paint = paint_of([250, 249, 245, 185]);
            let stroke = Stroke {
                width: ui.f(1.0),
                ..Default::default()
            };
            pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        }
    }
}

/// 绘制多窗口左上角的圆形陶土编号徽标（`1`, `2`, `3`...）。
pub(in crate::overlay) fn draw_window_number_badge(pixmap: &mut Pixmap, rect: SelRect, number: usize, ui: Ui) {
    let r = ui.f(12.0);
    let inset = ui.f(8.0) + r;
    let cx = (rect.x as f32 + inset)
        .min((rect.x + rect.w) as f32 - r - 2.0)
        .max(rect.x as f32 + r);
    let cy = (rect.y as f32 + inset)
        .min((rect.y + rect.h) as f32 - r - 2.0)
        .max(rect.y as f32 + r);

    // 柔和接触阴影
    let mut shadow_pb = PathBuilder::new();
    shadow_pb.push_circle(cx, cy + ui.f(1.5), r + ui.f(1.2));
    if let Some(sp) = shadow_pb.finish() {
        let mut spaint = paint_of([0, 0, 0, 56]);
        spaint.anti_alias = true;
        pixmap.fill_path(&sp, &spaint, FillRule::Winding, Transform::identity(), None);
    }

    // 陶土实心圆 + 暖象牙外环
    let mut pb = PathBuilder::new();
    pb.push_circle(cx, cy, r);
    if let Some(circle) = pb.finish() {
        let mut fill = paint_of([ACCENT[0], ACCENT[1], ACCENT[2], 255]);
        fill.anti_alias = true;
        pixmap.fill_path(&circle, &fill, FillRule::Winding, Transform::identity(), None);

        let mut rim = paint_of([250, 249, 245, 240]);
        rim.anti_alias = true;
        let stroke = Stroke {
            width: ui.f(1.6),
            ..Default::default()
        };
        pixmap.stroke_path(&circle, &rim, &stroke, Transform::identity(), None);
    }

    let label = number.to_string();
    let font_sz = if number >= 10 { ui.f(11.5) } else { ui.f(13.0) };
    let spec = FontSpec::mono_medium(font_sz);
    let (tw, th) = dwrite::measure(&label, &spec);
    dwrite::draw(
        pixmap,
        Point::new(cx - tw * 0.5, cy - th * 0.5 - ui.f(0.4)),
        &label,
        &spec,
        [250, 249, 245, 255],
        Transform::identity(),
    );
}

pub(super) fn stroke_terracotta_contour(pixmap: &mut Pixmap, path: &Path, ui: Ui) {
    let mut halo = paint_of([250, 249, 245, 190]);
    halo.anti_alias = true;
    let halo_stroke = Stroke {
        width: ui.f(3.4),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    pixmap.stroke_path(path, &halo, &halo_stroke, Transform::identity(), None);

    let mut accent = paint_of([ACCENT[0], ACCENT[1], ACCENT[2], 255]);
    accent.anti_alias = true;
    let stroke = Stroke {
        width: ui.f(2.0),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    pixmap.stroke_path(path, &accent, &stroke, Transform::identity(), None);
}

pub(super) fn draw_vertex_dot(pixmap: &mut Pixmap, pt: (f32, f32), close_highlight: bool, ui: Ui) {
    if close_highlight {
        let mut halo_pb = PathBuilder::new();
        halo_pb.push_circle(pt.0, pt.1, ui.f(9.0));
        if let Some(hp) = halo_pb.finish() {
            let mut hp_paint = paint_of([ACCENT[0], ACCENT[1], ACCENT[2], 72]);
            hp_paint.anti_alias = true;
            pixmap.fill_path(&hp, &hp_paint, FillRule::Winding, Transform::identity(), None);
        }
    }
    let radius = if close_highlight { ui.f(5.5) } else { ui.f(4.0) };
    let mut pb = PathBuilder::new();
    pb.push_circle(pt.0, pt.1, radius);
    if let Some(circle) = pb.finish() {
        let mut fill = if close_highlight {
            paint_of([ACCENT[0], ACCENT[1], ACCENT[2], 255])
        } else {
            paint_of([250, 249, 245, 255])
        };
        fill.anti_alias = true;
        pixmap.fill_path(&circle, &fill, FillRule::Winding, Transform::identity(), None);

        let mut ring = if close_highlight {
            paint_of([250, 249, 245, 255])
        } else {
            paint_of([ACCENT[0], ACCENT[1], ACCENT[2], 255])
        };
        ring.anti_alias = true;
        let stroke = Stroke {
            width: ui.f(1.6),
            ..Default::default()
        };
        pixmap.stroke_path(&circle, &ring, &stroke, Transform::identity(), None);
    }
}
