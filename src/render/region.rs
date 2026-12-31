// SPDX-License-Identifier: GPL-3.0-only
//! 区域类标注的逐像素渲染：高亮（荧光笔）与高斯模糊。
//!
//! 两者都是整块区域的像素运算，圆角通过 `mask::corner_coverage` 施加；
//! **`corner == 0` 走原有快速路径**，不引入任何逐像素距离计算（性能红线，见 `docs/perf-m5.md`）。

use tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform};

use super::blur;
use super::mask::{self, FRect, Region};
use crate::editor::{BlurMode, Point, Style};

/// 荧光笔透明度（半透明块 + 正片叠底，透出底图文字）。
const HIGHLIGHT_ALPHA: u8 = 150;

/// 对象矩形 →（裁剪到画布的像素区域，完整对象矩形）。
/// 两者必须分开：脏区重绘时区域会被裁剪，但圆角要按**完整**对象矩形算。
fn mapped_rect(pixmap: &Pixmap, a: Point, b: Point, tr: Transform) -> Option<(Region, FRect)> {
    // 变换目前只有导出烘焙的纯平移；写成通用仿射，避免依赖 tiny-skia 的 Point 类型
    let map = |p: Point| Point::new(tr.sx * p.x + tr.kx * p.y + tr.tx, tr.ky * p.x + tr.sy * p.y + tr.ty);
    let (pa, pb) = (map(a), map(b));
    let full = (pa.x.min(pb.x), pa.y.min(pb.y), pa.x.max(pb.x), pa.y.max(pb.y));
    let (gx0, gy0) = (full.0.floor() as i32, full.1.floor() as i32);
    let (gx1, gy1) = (full.2.ceil() as i32, full.3.ceil() as i32);
    if gx1 - gx0 < 1 || gy1 - gy0 < 1 {
        return None;
    }
    Some((mask::clip_region(pixmap, (gx0, gy0, gx1, gy1))?, full))
}

/// 高亮：只取调色板 RGB（alpha 固定为荧光笔透明度）。
/// 逐像素混合 `dst × (1-a + a×src/255)`（正片叠底的半透明形式）：
/// 白底被染成淡黄、深色文字几乎不变，不遮挡底图。纯 CPU 整数运算。
/// `corner > 0` 时四角按覆盖率在「原像素」与「染色像素」之间插值。
pub(super) fn draw_highlight(pixmap: &mut Pixmap, a: Point, b: Point, corner: f32, style: &Style, tr: Transform) {
    let Some((region, full)) = mapped_rect(pixmap, a, b, tr) else {
        return;
    };
    let (x0, y0, x1, y1) = region;
    let (rw, rh) = ((x1 - x0) as usize, (y1 - y0) as usize);
    let stride = pixmap.width() as usize;
    // 预计算各通道系数：coef = 255 - a + a×src/255（融合 style.opacity）
    let alpha = ((HIGHLIGHT_ALPHA as f32) * style.opacity.clamp(0.15, 1.0))
        .round()
        .clamp(1.0, 255.0) as u32;
    let inv = 255 - alpha;
    let coef = [
        inv + alpha * style.color[0] as u32 / 255,
        inv + alpha * style.color[1] as u32 / 255,
        inv + alpha * style.color[2] as u32 / 255,
    ];
    let r = mask::clamp_radius(full, corner);
    let data = pixmap.data_mut();

    if r < 0.5 {
        // 直角快速路径：与加圆角前逐字节一致，不做任何逐像素判定
        for row in 0..rh {
            let base = ((y0 as usize + row) * stride + x0 as usize) * 4;
            for col in 0..rw {
                tint_px(data, base + col * 4, &coef);
            }
        }
        return;
    }
    // 圆角：只有四角方块内的像素才逐像素算覆盖率，直边行整行走快速路径
    let bands = mask::CornerBands::new(region, full, r);
    for row in 0..rh {
        let base = ((y0 as usize + row) * stride + x0 as usize) * 4;
        if !bands.row_cornered(row) {
            for col in 0..rw {
                tint_px(data, base + col * 4, &coef);
            }
            continue;
        }
        let py = (y0 + row as i32) as f32 + 0.5;
        for col in 0..rw {
            if col >= bands.n_left && col < bands.r_start {
                tint_px(data, base + col * 4, &coef);
                continue;
            }
            let px = (x0 + col as i32) as f32 + 0.5;
            let cov = mask::corner_coverage(px, py, full, r);
            if cov <= 0.0 {
                continue;
            }
            let off = base + col * 4;
            for c in 0..3 {
                let d = data[off + c] as u32;
                let tinted = (d * coef[c] / 255) as f32;
                data[off + c] = (d as f32 + (tinted - d as f32) * cov) as u8;
            }
        }
    }
}

/// 单像素染色（`coef = 255 - a + a×src/255`）；直角快速路径与圆角中间段共用。
#[inline]
fn tint_px(data: &mut [u8], off: usize, coef: &[u32; 3]) {
    for c in 0..3 {
        let d = data[off + c] as u32;
        data[off + c] = (d * coef[c] / 255) as u8;
    }
}

/// 自由画笔荧光笔：先在局部遮罩栅格化圆头平滑笔迹，再按覆盖度施加正片叠底染色，
/// 保持底图深色文字锐利清晰。
pub(super) fn draw_highlight_brush(pixmap: &mut Pixmap, pts: &[Point], width: f32, style: &Style, tr: Transform) {
    if pts.is_empty() {
        return;
    }
    let map = |p: Point| Point::new(tr.sx * p.x + tr.kx * p.y + tr.tx, tr.ky * p.x + tr.sy * p.y + tr.ty);
    let mapped: Vec<Point> = pts.iter().map(|&p| map(p)).collect();
    let (mut fx0, mut fy0, mut fx1, mut fy1) = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for &p in &mapped {
        fx0 = fx0.min(p.x);
        fy0 = fy0.min(p.y);
        fx1 = fx1.max(p.x);
        fy1 = fy1.max(p.y);
    }
    let pad = width * 0.5 + 2.0;
    let raw = (
        (fx0 - pad).floor() as i32,
        (fy0 - pad).floor() as i32,
        (fx1 + pad).ceil() as i32,
        (fy1 + pad).ceil() as i32,
    );
    let Some(region) = mask::clip_region(pixmap, raw) else {
        return;
    };
    let (x0, y0, x1, y1) = region;
    let (rw, rh) = ((x1 - x0) as u32, (y1 - y0) as u32);
    let Some(mut alpha_mask) = Pixmap::new(rw, rh) else {
        return;
    };
    rasterize_brush_mask(&mut alpha_mask, &mapped, x0 as f32, y0 as f32, width);

    let base_alpha = ((HIGHLIGHT_ALPHA as f32) * style.opacity.clamp(0.15, 1.0))
        .round()
        .clamp(1.0, 255.0) as u32;
    let inv = 255 - base_alpha;
    let coef = [
        inv + base_alpha * style.color[0] as u32 / 255,
        inv + base_alpha * style.color[1] as u32 / 255,
        inv + base_alpha * style.color[2] as u32 / 255,
    ];

    let (rw_u, rh_u) = (rw as usize, rh as usize);
    let stride = pixmap.width() as usize;
    let mask_data = alpha_mask.data();
    let data = pixmap.data_mut();
    for row in 0..rh_u {
        let dst_row = ((y0 as usize + row) * stride + x0 as usize) * 4;
        let src_row = row * rw_u * 4;
        for col in 0..rw_u {
            let cov = mask_data[src_row + col * 4 + 3];
            if cov == 0 {
                continue;
            }
            let doff = dst_row + col * 4;
            if cov == 255 {
                tint_px(data, doff, &coef);
            } else {
                let cov_f = cov as f32 / 255.0;
                for c in 0..3 {
                    let d = data[doff + c] as u32;
                    let tinted = (d * coef[c] / 255) as f32;
                    data[doff + c] = (d as f32 + (tinted - d as f32) * cov_f) as u8;
                }
            }
        }
    }
}

/// 高斯模糊 / 多纹理马赛克 / 毛玻璃 / 纯色遮挡（含自动底色抹平）/ 智能擦除：
/// 均在像素图上原地处理，`corner > 0` 时四角按圆角遮罩平滑融合。
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_blur(
    pixmap: &mut Pixmap,
    a: Point,
    b: Point,
    radius: f32,
    corner: f32,
    mode: BlurMode,
    style: &Style,
    tr: Transform,
) {
    let Some((region, full)) = mapped_rect(pixmap, a, b, tr) else {
        return;
    };
    let (x0, y0, x1, y1) = region;
    if mode == BlurMode::Solid {
        let color = if crate::editor::is_auto_bg_color(style.color) {
            let sampled = blur::sample_border_bg_color(pixmap, x0, y0, x1 - x0, y1 - y0);
            let alpha = if style.opacity < 1.0 {
                (255.0 * style.opacity.clamp(0.0, 1.0)).round().clamp(0.0, 255.0) as u8
            } else {
                255
            };
            [sampled[0], sampled[1], sampled[2], alpha]
        } else {
            style.effective_color()
        };
        let r = mask::clamp_radius(full, corner);
        if let Some(path) = super::rounded_rect_path(full.0, full.1, full.2, full.3, r) {
            let paint = super::solid_paint(color);
            pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
        return;
    }
    let apply = |pm: &mut Pixmap| match mode {
        BlurMode::Mosaic => blur::mosaic_region(pm, x0, y0, x1 - x0, y1 - y0, radius),
        BlurMode::Diamond => blur::diamond_mosaic_region(pm, x0, y0, x1 - x0, y1 - y0, radius),
        BlurMode::Hexagon => blur::hexagon_mosaic_region(pm, x0, y0, x1 - x0, y1 - y0, radius),
        BlurMode::Frosted => blur::frosted_region(pm, x0, y0, x1 - x0, y1 - y0, radius),
        BlurMode::Gaussian => blur::box_blur_region(pm, x0, y0, x1 - x0, y1 - y0, radius, 2),
        BlurMode::Inpaint => super::inpaint::inpaint_rect(pm, x0, y0, x1 - x0, y1 - y0),
        BlurMode::Solid => {}
    };
    let r = mask::clamp_radius(full, corner);
    if r < 0.5 {
        apply(pixmap);
        return;
    }
    // 效果是就地修改，圆角处要恢复的「原像素」必须在处理前备份
    let backup = mask::copy_region(pixmap, region);
    apply(pixmap);
    mask::restore_compact(pixmap, &backup, region, full, r);
}

/// 自由画笔马赛克（方形 / 菱形 / 六边形）/ 毛玻璃 / 高斯模糊 / 纯色遮挡 / 智能擦除。
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_blur_brush(
    pixmap: &mut Pixmap,
    pts: &[Point],
    brush_size: f32,
    radius: f32,
    mode: BlurMode,
    style: &Style,
    tr: Transform,
) {
    if pts.is_empty() {
        return;
    }
    let map = |p: Point| Point::new(tr.sx * p.x + tr.kx * p.y + tr.tx, tr.ky * p.x + tr.sy * p.y + tr.ty);
    let mapped: Vec<Point> = pts.iter().map(|&p| map(p)).collect();

    if mode == BlurMode::Inpaint {
        let coords: Vec<(f32, f32)> = mapped.iter().map(|p| (p.x, p.y)).collect();
        super::inpaint::inpaint_stroke(pixmap, &coords, (brush_size * 0.5).max(1.0));
        return;
    }

    let (mut fx0, mut fy0, mut fx1, mut fy1) = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for &p in &mapped {
        fx0 = fx0.min(p.x);
        fy0 = fy0.min(p.y);
        fx1 = fx1.max(p.x);
        fy1 = fy1.max(p.y);
    }
    let pad = brush_size * 0.5 + 2.0;
    let raw = (
        (fx0 - pad).floor() as i32,
        (fy0 - pad).floor() as i32,
        (fx1 + pad).ceil() as i32,
        (fy1 + pad).ceil() as i32,
    );

    if mode == BlurMode::Solid {
        let color = if crate::editor::is_auto_bg_color(style.color) {
            let sampled =
                blur::sample_border_bg_color(pixmap, raw.0, raw.1, (raw.2 - raw.0).max(1), (raw.3 - raw.1).max(1));
            let alpha = if style.opacity < 1.0 {
                (255.0 * style.opacity.clamp(0.0, 1.0)).round().clamp(0.0, 255.0) as u8
            } else {
                255
            };
            [sampled[0], sampled[1], sampled[2], alpha]
        } else {
            style.effective_color()
        };
        draw_solid_brush(pixmap, &mapped, brush_size, color);
        return;
    }

    let Some(region) = mask::clip_region(pixmap, raw) else {
        return;
    };
    let (x0, y0, x1, y1) = region;
    let (rw, rh) = ((x1 - x0) as u32, (y1 - y0) as u32);
    let Some(mut alpha_mask) = Pixmap::new(rw, rh) else {
        return;
    };
    rasterize_brush_mask(&mut alpha_mask, &mapped, x0 as f32, y0 as f32, brush_size);

    let backup = mask::copy_region(pixmap, region);
    match mode {
        BlurMode::Mosaic => blur::mosaic_region(pixmap, x0, y0, x1 - x0, y1 - y0, radius),
        BlurMode::Diamond => blur::diamond_mosaic_region(pixmap, x0, y0, x1 - x0, y1 - y0, radius),
        BlurMode::Hexagon => blur::hexagon_mosaic_region(pixmap, x0, y0, x1 - x0, y1 - y0, radius),
        BlurMode::Frosted => blur::frosted_region(pixmap, x0, y0, x1 - x0, y1 - y0, radius),
        BlurMode::Gaussian => blur::box_blur_region(pixmap, x0, y0, x1 - x0, y1 - y0, radius, 2),
        BlurMode::Solid | BlurMode::Inpaint => {}
    }

    let (rw_u, rh_u) = (rw as usize, rh as usize);
    let stride = pixmap.width() as usize;
    let mask_data = alpha_mask.data();
    let data = pixmap.data_mut();
    for row in 0..rh_u {
        let dst_row = ((y0 as usize + row) * stride + x0 as usize) * 4;
        let src_row = row * rw_u * 4;
        for col in 0..rw_u {
            let soff = src_row + col * 4;
            let a = mask_data[soff + 3];
            if a == 255 {
                continue;
            }
            let doff = dst_row + col * 4;
            if a == 0 {
                data[doff..doff + 4].copy_from_slice(&backup[soff..soff + 4]);
            } else {
                let a32 = a as u32;
                let inv = 255 - a32;
                for c in 0..4 {
                    data[doff + c] = ((backup[soff + c] as u32 * inv + data[doff + c] as u32 * a32 + 127) / 255) as u8;
                }
            }
        }
    }
}

/// 纯色画笔遮挡：直接在目标画布上绘制圆端帽平滑纯色笔迹（单点退化为实心圆斑）。
fn draw_solid_brush(pixmap: &mut Pixmap, pts: &[Point], brush_size: f32, color: [u8; 4]) {
    let mut paint = super::solid_paint(color);
    paint.anti_alias = true;
    if pts.len() >= 2 {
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
                pb.line_to(mx, my);
                emitted = true;
            } else {
                pb.quad_to(p0.x, p0.y, mx, my);
            }
        }
        if emitted {
            let last = pts[pts.len() - 1];
            pb.line_to(last.x, last.y);
            if let Some(path) = pb.finish() {
                let stroke = Stroke {
                    width: brush_size.max(1.0),
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    ..Default::default()
                };
                pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
                return;
            }
        }
    }
    let mut pb = PathBuilder::new();
    pb.push_circle(pts[0].x, pts[0].y, (brush_size * 0.5).max(1.0));
    if let Some(path) = pb.finish() {
        pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }
}

/// 在局部遮罩画布上绘制圆头平滑路径（单点或近重合点绘制圆形点涂）。
fn rasterize_brush_mask(mask: &mut Pixmap, pts: &[Point], ox: f32, oy: f32, brush_size: f32) {
    let mut white = Paint::default();
    white.set_color_rgba8(255, 255, 255, 255);
    white.anti_alias = true;
    if pts.len() >= 2 {
        let mut pb = PathBuilder::new();
        pb.move_to(pts[0].x - ox, pts[0].y - oy);
        let mut emitted = false;
        for i in 1..pts.len() {
            let (p0, p1) = (pts[i - 1], pts[i]);
            let (dx, dy) = (p1.x - p0.x, p1.y - p0.y);
            if dx * dx + dy * dy < 0.25 {
                continue;
            }
            let (mx, my) = ((p0.x + p1.x) * 0.5, (p0.y + p1.y) * 0.5);
            if !emitted {
                pb.line_to(mx - ox, my - oy);
                emitted = true;
            } else {
                pb.quad_to(p0.x - ox, p0.y - oy, mx - ox, my - oy);
            }
        }
        if emitted {
            let last = pts[pts.len() - 1];
            pb.line_to(last.x - ox, last.y - oy);
            if let Some(path) = pb.finish() {
                let stroke = Stroke {
                    width: brush_size.max(1.0),
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    ..Default::default()
                };
                mask.stroke_path(&path, &white, &stroke, Transform::identity(), None);
                return;
            }
        }
    }
    let mut pb = PathBuilder::new();
    pb.push_circle(pts[0].x - ox, pts[0].y - oy, (brush_size * 0.5).max(1.0));
    if let Some(path) = pb.finish() {
        mask.fill_path(&path, &white, FillRule::Winding, Transform::identity(), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::{Kind, Object};
    use tiny_skia::Color;

    fn pixel(p: &Pixmap, x: u32, y: u32) -> (u8, u8, u8, u8) {
        let off = ((y * p.width() + x) * 4) as usize;
        (p.data()[off], p.data()[off + 1], p.data()[off + 2], p.data()[off + 3])
    }

    fn highlight(a: (f32, f32), b: (f32, f32), corner: f32) -> Object {
        Object {
            kind: Kind::Highlight {
                a: Point::new(a.0, a.1),
                b: Point::new(b.0, b.1),
                corner,
            },
            style: Style::new([255, 240, 0, 255], 2.0),
        }
    }

    fn blank(w: u32, h: u32) -> Pixmap {
        let mut p = Pixmap::new(w, h).unwrap();
        p.fill(Color::from_rgba8(255, 255, 255, 255));
        p
    }

    fn white_block(p: &mut Pixmap, x: i32, y: i32, size: i32) {
        let w = p.width() as i32;
        for dy in y..y + size {
            for dx in x..x + size {
                let off = ((dy * w + dx) * 4) as usize;
                p.data_mut()[off..off + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
    }

    /// 圆角高亮：四角不被染色、直边与中心被染色（与直角版对比）。
    #[test]
    fn highlight_corner_leaves_corners_untouched() {
        let mut p = blank(80, 60);
        crate::render::draw_object(&mut p, &highlight((10.0, 10.0), (70.0, 50.0), 12.0));

        assert_eq!(pixel(&p, 5, 5), (255, 255, 255, 255), "对象外应保持原样");
        assert_eq!(pixel(&p, 10, 10), (255, 255, 255, 255), "圆角处应未被染色");
        assert_eq!(pixel(&p, 69, 49), (255, 255, 255, 255), "右下圆角也应未被染色");
        let (_, g, b, _) = pixel(&p, 40, 30);
        assert!(g < 255 && b < 160, "中心应被染黄：g={g} b={b}");
        let (_, g, b, _) = pixel(&p, 40, 10);
        assert!(g < 255 && b < 160, "上直边应被染色：g={g} b={b}");
    }

    /// 圆角模糊：四角恢复成模糊前的原像素（含未被模糊的亮块），中心被平滑。
    #[test]
    fn blur_corner_keeps_original_pixels_at_corners() {
        let mut p = Pixmap::new(60, 60).unwrap();
        p.fill(Color::from_rgba8(0, 0, 0, 255));
        white_block(&mut p, 6, 6, 4); // 落在左上圆角的切角区内
        white_block(&mut p, 27, 27, 5); // 落在中心，会被模糊
        let obj = Object {
            kind: Kind::Blur {
                a: Point::new(5.0, 5.0),
                b: Point::new(55.0, 55.0),
                radius: 6.0,
                corner: 20.0,
                mode: BlurMode::Gaussian,
            },
            style: Style::new([0, 0, 0, 255], 2.0),
        };
        crate::render::draw_object(&mut p, &obj);

        assert_eq!(
            pixel(&p, 7, 7),
            (255, 255, 255, 255),
            "圆角处应恢复模糊前的原像素（亮块未被模糊）"
        );
        let (center, _, _, _) = pixel(&p, 29, 29);
        assert!(center > 0 && center < 200, "中心亮块应被模糊：r={center}");
        assert_eq!(pixel(&p, 0, 0), (0, 0, 0, 255), "模糊区域外不变");
    }

    /// 像素马赛克：块内像素完全均匀且支持圆角遮罩。
    #[test]
    fn mosaic_averages_blocks_and_respects_corners() {
        let mut p = Pixmap::new(64, 64).unwrap();
        p.fill(Color::from_rgba8(0, 0, 0, 255));
        white_block(&mut p, 6, 6, 4); // 左上切角区外，应保留纯白
        white_block(&mut p, 24, 24, 4); // 落在 8x8 马赛克块内（1/4 面积白 → 均值约 63）
        let obj = Object {
            kind: Kind::Blur {
                a: Point::new(8.0, 8.0),
                b: Point::new(56.0, 56.0),
                radius: 8.0,
                corner: 16.0,
                mode: BlurMode::Mosaic,
            },
            style: Style::new([0, 0, 0, 255], 2.0),
        };
        crate::render::draw_object(&mut p, &obj);

        assert_eq!(pixel(&p, 7, 7), (255, 255, 255, 255), "区域外应保持原像素");
        // (24..32, 24..32) 同属一个 8x8 马赛克块，块内所有像素应完全一致
        let p0 = pixel(&p, 24, 24);
        let p1 = pixel(&p, 31, 31);
        assert_eq!(p0, p1, "同一马赛克块内像素应完全相同");
        assert!(p0.0 > 40 && p0.0 < 90, "块平均亮度应接近 63，实际 {}", p0.0);
    }

    /// 自由画笔马赛克 / 高斯模糊：笔迹沿线被像素化或平滑，远离笔迹的像素毫发无伤；单点支持圆斑点涂。
    #[test]
    fn blur_brush_affects_stroke_and_leaves_far_pixels_untouched() {
        let mut pm = Pixmap::new(100, 100).unwrap();
        pm.fill(Color::from_rgba8(0, 0, 0, 255));
        white_block(&mut pm, 48, 28, 4); // 落在笔迹中心
        white_block(&mut pm, 80, 80, 6); // 远离笔迹，必须完全保留纯白

        let stroke_obj = Object {
            kind: Kind::BlurBrush {
                pts: std::sync::Arc::new(vec![Point::new(20.0, 30.0), Point::new(80.0, 30.0)]),
                brush_size: 24.0,
                radius: 8.0,
                mode: BlurMode::Mosaic,
            },
            style: Style::new([0, 0, 0, 255], 2.0),
        };
        crate::render::draw_object(&mut pm, &stroke_obj);
        let stroked = pixel(&pm, 49, 29).0;
        assert!(stroked > 0 && stroked < 255, "笔迹上的白块应被马赛克均值化：{stroked}");
        assert_eq!(pixel(&pm, 82, 82), (255, 255, 255, 255), "远离笔迹的白块不应受影响");

        // 单点高斯模糊点涂
        let mut dab = Pixmap::new(80, 80).unwrap();
        dab.fill(Color::from_rgba8(0, 0, 0, 255));
        white_block(&mut dab, 38, 38, 4);
        white_block(&mut dab, 4, 4, 4);
        let dab_obj = Object {
            kind: Kind::BlurBrush {
                pts: std::sync::Arc::new(vec![Point::new(40.0, 40.0)]),
                brush_size: 28.0,
                radius: 4.0,
                mode: BlurMode::Gaussian,
            },
            style: Style::new([0, 0, 0, 255], 2.0),
        };
        crate::render::draw_object(&mut dab, &dab_obj);
        let mid = pixel(&dab, 39, 39).0;
        assert!(mid > 0 && mid < 255, "单点涂抹中心应被高斯模糊：{mid}");
        assert_eq!(pixel(&dab, 5, 5), (255, 255, 255, 255), "远离点涂处应保持原像素");
    }

    /// 纯色遮挡与智能擦除（矩形与画笔）：纯色块清晰填充目标色，智能擦除还原周边背景。
    #[test]
    fn blur_mode_solid_and_inpaint_work_for_rect_and_brush() {
        // 1) Solid 矩形遮挡
        let mut solid_pm = blank(80, 60);
        let solid_rect = Object {
            kind: Kind::Blur {
                a: Point::new(10.0, 10.0),
                b: Point::new(70.0, 50.0),
                radius: 16.0,
                corner: 10.0,
                mode: BlurMode::Solid,
            },
            style: Style::new([20, 20, 19, 255], 2.0),
        };
        crate::render::draw_object(&mut solid_pm, &solid_rect);
        assert_eq!(pixel(&solid_pm, 40, 30), (20, 20, 19, 255), "纯色块中心应填充指定色");
        assert_eq!(pixel(&solid_pm, 10, 10), (255, 255, 255, 255), "纯色块圆角外应保持白底");

        // 2) Inpaint 矩形智能擦除：蓝底中央红块应被擦除还原为蓝色
        let mut inp_pm = Pixmap::new(80, 80).unwrap();
        inp_pm.fill(Color::from_rgba8(60, 140, 210, 255));
        for y in 34..46 {
            for x in 34..46 {
                let off = (y * 80 + x) * 4;
                inp_pm.data_mut()[off..off + 4].copy_from_slice(&[240, 20, 20, 255]);
            }
        }
        let inp_rect = Object {
            kind: Kind::Blur {
                a: Point::new(32.0, 32.0),
                b: Point::new(48.0, 48.0),
                radius: 12.0,
                corner: 0.0,
                mode: BlurMode::Inpaint,
            },
            style: Style::new([0, 0, 0, 255], 2.0),
        };
        crate::render::draw_object(&mut inp_pm, &inp_rect);
        let (r, g, b, _) = pixel(&inp_pm, 40, 40);
        assert!(
            (r as i32 - 60).abs() <= 4 && (g as i32 - 140).abs() <= 4 && (b as i32 - 210).abs() <= 4,
            "智能擦除应将红块恢复为周边蓝底：got=({r},{g},{b})"
        );

        // 3) Inpaint 画笔智能擦除
        let mut brush_pm = Pixmap::new(80, 80).unwrap();
        brush_pm.fill(Color::from_rgba8(100, 180, 120, 255));
        for y in 36..44 {
            for x in 24..56 {
                let off = (y * 80 + x) * 4;
                brush_pm.data_mut()[off..off + 4].copy_from_slice(&[20, 20, 20, 255]);
            }
        }
        let inp_brush = Object {
            kind: Kind::BlurBrush {
                pts: std::sync::Arc::new(vec![Point::new(24.0, 40.0), Point::new(56.0, 40.0)]),
                brush_size: 16.0,
                radius: 8.0,
                mode: BlurMode::Inpaint,
            },
            style: Style::new([0, 0, 0, 255], 2.0),
        };
        crate::render::draw_object(&mut brush_pm, &inp_brush);
        let (r, g, b, _) = pixel(&brush_pm, 40, 40);
        assert!(
            (r as i32 - 100).abs() <= 5 && (g as i32 - 180).abs() <= 5 && (b as i32 - 120).abs() <= 5,
            "画笔智能擦除应重建周边绿底：got=({r},{g},{b})"
        );
    }

    /// 自由画笔荧光笔：染色白底且保留黑色文字。
    #[test]
    fn highlight_brush_tints_white_and_preserves_black() {
        let mut pm = blank(100, 60);
        // 中间放一条黑字带
        for x in 45..55 {
            let off = (30 * 100 + x) * 4;
            pm.data_mut()[off..off + 4].copy_from_slice(&[0, 0, 0, 255]);
        }
        let obj = Object {
            kind: Kind::HighlightBrush {
                pts: std::sync::Arc::new(vec![Point::new(15.0, 30.0), Point::new(85.0, 30.0)]),
                width: 18.0,
            },
            style: Style::new([255, 240, 0, 255], 4.0),
        };
        crate::render::draw_object(&mut pm, &obj);
        let (r, g, b, _) = pixel(&pm, 25, 30);
        assert_eq!(r, 255);
        assert!(g < 255 && b < 160, "白底应被荧光笔染黄：({r},{g},{b})");
        assert_eq!(pixel(&pm, 50, 30).0, 0, "笔迹下黑字应保持纯黑");
        assert_eq!(pixel(&pm, 5, 5), (255, 255, 255, 255), "笔迹外应不变");
    }

    /// 菱形马赛克 / 六边形马赛克 / 毛玻璃（矩形与圆角 + 自由画笔）。
    #[test]
    fn diamond_hexagon_frosted_work_for_rect_and_brush() {
        let make_pattern = || {
            let mut p = Pixmap::new(80, 80).unwrap();
            p.fill(Color::from_rgba8(30, 30, 30, 255));
            for y in 24..56 {
                for x in 24..56 {
                    let off = (y * 80 + x) * 4;
                    let c = if (x + y) % 6 < 3 { 245u8 } else { 15u8 };
                    p.data_mut()[off..off + 4].copy_from_slice(&[c, (x * 3) as u8, (y * 3) as u8, 255]);
                }
            }
            white_block(&mut p, 10, 10, 4); // 左上圆角外切角区，圆角时应保留纯白
            p
        };

        for mode in [BlurMode::Diamond, BlurMode::Hexagon, BlurMode::Frosted] {
            let orig = make_pattern();
            let mut rect_pm = orig.clone();
            let obj = Object {
                kind: Kind::Blur {
                    a: Point::new(8.0, 8.0),
                    b: Point::new(72.0, 72.0),
                    radius: 12.0,
                    corner: 16.0,
                    mode,
                },
                style: Style::new([0, 0, 0, 255], 2.0),
            };
            crate::render::draw_object(&mut rect_pm, &obj);
            assert_eq!(pixel(&rect_pm, 2, 2), (30, 30, 30, 255), "{mode:?} 区域外不应改动");
            assert_eq!(
                pixel(&rect_pm, 11, 11),
                (255, 255, 255, 255),
                "{mode:?} 圆角外应保留原像素"
            );
            let changed = (24..56u32)
                .flat_map(|y| (24..56u32).map(move |x| (x, y)))
                .filter(|&(x, y)| pixel(&rect_pm, x, y) != pixel(&orig, x, y))
                .count();
            assert!(changed > 200, "{mode:?} 矩形中心高频纹理应被明显改写：{changed}");

            // 画笔模式
            let mut brush_pm = orig.clone();
            let brush = Object {
                kind: Kind::BlurBrush {
                    pts: std::sync::Arc::new(vec![Point::new(24.0, 40.0), Point::new(56.0, 40.0)]),
                    brush_size: 22.0,
                    radius: 10.0,
                    mode,
                },
                style: Style::new([0, 0, 0, 255], 2.0),
            };
            crate::render::draw_object(&mut brush_pm, &brush);
            assert_eq!(
                pixel(&brush_pm, 11, 11),
                (255, 255, 255, 255),
                "{mode:?} 远离笔迹处应无损"
            );
            let brush_changed = (28..52u32)
                .flat_map(|y| (28..52u32).map(move |x| (x, y)))
                .filter(|&(x, y)| pixel(&brush_pm, x, y) != pixel(&orig, x, y))
                .count();
            assert!(brush_changed > 100, "{mode:?} 画笔沿线应被改写：{brush_changed}");
        }
    }

    /// 纯色遮盖 + AUTO_BG_COLOR（自动底色抹平）：矩形与画笔均将米白/白底上的深色文字条干净抹平为周边底色。
    #[test]
    fn solid_auto_bg_color_erases_dark_bar_into_surrounding_cream_for_rect_and_brush() {
        let cream = (250u8, 249u8, 245u8, 255u8);
        let dark = [20u8, 20u8, 19u8, 255u8];

        // 1) 矩形自动底色抹平
        let mut rect_pm = Pixmap::new(100, 60).unwrap();
        rect_pm.fill(Color::from_rgba8(cream.0, cream.1, cream.2, cream.3));
        for y in 24..36 {
            for x in 20..80 {
                let off = (y * 100 + x) * 4;
                rect_pm.data_mut()[off..off + 4].copy_from_slice(&dark);
            }
        }
        let rect_obj = Object {
            kind: Kind::Blur {
                a: Point::new(18.0, 22.0),
                b: Point::new(82.0, 38.0),
                radius: 12.0,
                corner: 4.0,
                mode: BlurMode::Solid,
            },
            style: Style::new(crate::editor::AUTO_BG_COLOR, 2.0),
        };
        crate::render::draw_object(&mut rect_pm, &rect_obj);
        assert_eq!(
            pixel(&rect_pm, 50, 30),
            cream,
            "矩形自动底色应将深色文字条抹平为周边米白色"
        );
        assert_eq!(pixel(&rect_pm, 30, 30), cream);

        // 2) 画笔自动底色抹平
        let mut brush_pm = Pixmap::new(100, 60).unwrap();
        brush_pm.fill(Color::from_rgba8(cream.0, cream.1, cream.2, cream.3));
        for y in 27..33 {
            for x in 22..78 {
                let off = (y * 100 + x) * 4;
                brush_pm.data_mut()[off..off + 4].copy_from_slice(&dark);
            }
        }
        let brush_obj = Object {
            kind: Kind::BlurBrush {
                pts: std::sync::Arc::new(vec![Point::new(22.0, 30.0), Point::new(78.0, 30.0)]),
                brush_size: 16.0,
                radius: 10.0,
                mode: BlurMode::Solid,
            },
            style: Style::new(crate::editor::AUTO_BG_COLOR, 2.0),
        };
        crate::render::draw_object(&mut brush_pm, &brush_obj);
        assert_eq!(
            pixel(&brush_pm, 50, 30),
            cream,
            "画笔自动底色应将深色文字条抹平为周边米白色"
        );
        assert_eq!(pixel(&brush_pm, 25, 30), cream);
    }
}
