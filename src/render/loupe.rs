// SPDX-License-Identifier: GPL-3.0-only
//! 标注放大镜镜头渲染（`Kind::Loupe`）：
//! 先快照源区域再就地双线性放大采样，配合柔影、暖象牙内高光环与彩色外框，
//! 覆盖层实时渲染与 `bake_objects` 导出完全一致。

use tiny_skia::{FillRule, LineCap, Paint, PathBuilder, Pixmap, Stroke, Transform};

use super::mask;
use crate::editor::{Point, Style};

/// 渲染圆形放大镜标注（`tr` 用于导出烘焙坐标平移）。
pub(super) fn draw_loupe(pixmap: &mut Pixmap, center: Point, radius: f32, zoom: f32, style: &Style, tr: Transform) {
    draw_loupe_with_source(pixmap, center, center, radius, zoom, style, tr);
}

/// 绘制放大镜源圆与镜头圆之间的细连接线：
/// 当两圆心距离大于 `source_r + lens_r`（无重叠）时，从源圆周连向镜头圆周，
/// 使用深浅双层微光晕包裹 1.5px 抗锯齿细线以在任意明暗底图上清晰可见；重叠时省略并返回 `false`。
pub(crate) fn draw_loupe_connector(
    pixmap: &mut Pixmap,
    source: (f32, f32),
    source_r: f32,
    lens: (f32, f32),
    lens_r: f32,
    color: [u8; 4],
) -> bool {
    let dx = lens.0 - source.0;
    let dy = lens.1 - source.1;
    let dist = dx.hypot(dy);
    if !dist.is_finite() || dist <= source_r + lens_r {
        return false;
    }
    let (ux, uy) = (dx / dist, dy / dist);
    let x0 = source.0 + ux * source_r;
    let y0 = source.1 + uy * source_r;
    let x1 = lens.0 - ux * lens_r;
    let y1 = lens.1 - uy * lens_r;
    let mut pb = PathBuilder::new();
    pb.move_to(x0, y0);
    pb.line_to(x1, y1);
    let Some(path) = pb.finish() else {
        return false;
    };

    let core_alpha = color[3].max(220);
    for (width, rgba) in [
        (3.5f32, [20u8, 20, 19, 90]),
        (2.5f32, [250, 249, 245, 210]),
        (1.5f32, [color[0], color[1], color[2], core_alpha]),
    ] {
        let mut paint = Paint::default();
        paint.set_color_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]);
        paint.anti_alias = true;
        let stroke = Stroke {
            width,
            line_cap: LineCap::Round,
            ..Default::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
    true
}

/// 渲染支持源采样区与镜头分离的圆形放大镜（同心时省略源圈与连接线，偏移分离时自动补画源圈与连接线）。
pub(crate) fn draw_loupe_with_source(
    pixmap: &mut Pixmap,
    source: Point,
    lens: Point,
    radius: f32,
    zoom: f32,
    style: &Style,
    tr: Transform,
) {
    let scx = tr.sx * source.x + tr.kx * source.y + tr.tx;
    let scy = tr.ky * source.x + tr.sy * source.y + tr.ty;
    let lcx = tr.sx * lens.x + tr.kx * lens.y + tr.tx;
    let lcy = tr.ky * lens.x + tr.sy * lens.y + tr.ty;
    let scale = (tr.sx.abs() + tr.sy.abs()) * 0.5;
    let rad = radius * if scale > 1e-3 { scale } else { 1.0 };
    if rad < 2.0 {
        return;
    }
    let zoom = zoom.clamp(1.25, 6.0);
    let source_r = (rad / zoom).max(2.0);
    let border_w = style.width.clamp(2.0, 8.0);
    let (pw, ph) = (pixmap.width() as i32, pixmap.height() as i32);
    let outer_pad = rad + border_w * 0.5 + 8.0;
    let lens_visible =
        lcx + outer_pad >= 0.0 && lcy + outer_pad >= 0.0 && lcx - outer_pad < pw as f32 && lcy - outer_pad < ph as f32;
    let src_visible = scx + source_r + 4.0 >= 0.0
        && scy + source_r + 4.0 >= 0.0
        && scx - source_r - 4.0 < pw as f32
        && scy - source_r - 4.0 < ph as f32;
    if !lens_visible && !src_visible {
        return;
    }

    // 1) 在写入连接线、投影与放大像素之前快照源采样区域
    let src_half = source_r + 3.0;
    let sx0 = (scx - src_half).floor().clamp(0.0, (pw - 1).max(0) as f32) as i32;
    let sy0 = (scy - src_half).floor().clamp(0.0, (ph - 1).max(0) as f32) as i32;
    let sx1 = (scx + src_half).ceil().clamp(0.0, pw as f32) as i32;
    let sy1 = (scy + src_half).ceil().clamp(0.0, ph as f32) as i32;
    if sx1 <= sx0 || sy1 <= sy0 {
        return;
    }
    let src_w = (sx1 - sx0) as usize;
    let src_h = (sy1 - sy0) as usize;
    let snapshot = mask::copy_region(pixmap, (sx0, sy0, sx1, sy1));
    if snapshot.len() < src_w * src_h * 4 {
        return;
    }

    // 1b) 源采样圆与镜头圆不重叠时绘制源区指示圈与连接线
    if (lcx - scx).hypot(lcy - scy) > source_r + rad {
        stroke_ring(pixmap, scx, scy, source_r, [20, 20, 19, 90], 3.0);
        stroke_ring(pixmap, scx, scy, source_r, [250, 249, 245, 210], 2.0);
        stroke_ring(
            pixmap,
            scx,
            scy,
            source_r,
            [style.color[0], style.color[1], style.color[2], style.color[3].max(220)],
            1.2,
        );
        draw_loupe_connector(
            pixmap,
            (scx, scy),
            source_r,
            (lcx, lcy),
            rad + border_w * 0.5,
            style.color,
        );
    }

    // 2) 柔和圆形下投影（向下偏 2px，分层叠加总不透明度约 36）
    for (dr, alpha) in [(3.5f32, 14u8), (1.5, 22)] {
        let mut pb = PathBuilder::new();
        pb.push_circle(lcx, lcy + 2.0, rad + border_w * 0.5 + dr);
        if let Some(path) = pb.finish() {
            let mut shadow = Paint::default();
            shadow.set_color_rgba8(0, 0, 0, alpha);
            shadow.anti_alias = true;
            pixmap.fill_path(&path, &shadow, FillRule::Winding, Transform::identity(), None);
        }
    }

    // 3) 圆内双线性放大采样 + 1px 外缘抗锯齿
    let dx0 = (lcx - rad - 1.0).floor().max(0.0) as i32;
    let dy0 = (lcy - rad - 1.0).floor().max(0.0) as i32;
    let dx1 = (lcx + rad + 1.0).ceil().min(pw as f32) as i32;
    let dy1 = (lcy + rad + 1.0).ceil().min(ph as f32) as i32;
    let stride = pixmap.width() as usize;
    let data = pixmap.data_mut();
    let inv_zoom = 1.0 / zoom;
    for py in dy0..dy1 {
        let dy = py as f32 + 0.5 - lcy;
        let row_off = py as usize * stride;
        for px in dx0..dx1 {
            let dx = px as f32 + 0.5 - lcx;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist > rad + 0.5 {
                continue;
            }
            let cov = (rad + 0.5 - dist).clamp(0.0, 1.0);
            let sx = (scx + dx * inv_zoom) - 0.5 - sx0 as f32;
            let sy = (scy + dy * inv_zoom) - 0.5 - sy0 as f32;
            let sample = sample_bilinear(&snapshot, src_w, src_h, sx, sy);
            let off = (row_off + px as usize) * 4;
            if cov >= 0.999 {
                data[off..off + 4].copy_from_slice(&sample);
            } else {
                for c in 0..4 {
                    let dst_v = data[off + c] as f32;
                    let src_v = sample[c] as f32;
                    data[off + c] = (dst_v + (src_v - dst_v) * cov).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }

    // 4) 光学玻璃内高光细环（暖象牙白 #FAF9F5）+ 彩色外框
    let inner_r = (rad - border_w * 0.5 - 0.6).max(1.0);
    stroke_ring(pixmap, lcx, lcy, inner_r, [250, 249, 245, 190], 1.2);
    stroke_ring(pixmap, lcx, lcy, rad, style.color, border_w);
}

fn stroke_ring(pixmap: &mut Pixmap, cx: f32, cy: f32, radius: f32, color: [u8; 4], width: f32) {
    let mut pb = PathBuilder::new();
    pb.push_circle(cx, cy, radius);
    let Some(path) = pb.finish() else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color_rgba8(color[0], color[1], color[2], color[3]);
    paint.anti_alias = true;
    let stroke = Stroke {
        width,
        ..Default::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

fn sample_bilinear(buf: &[u8], w: usize, h: usize, x: f32, y: f32) -> [u8; 4] {
    let max_x = w.saturating_sub(1) as f32;
    let max_y = h.saturating_sub(1) as f32;
    let cx = x.clamp(0.0, max_x);
    let cy = y.clamp(0.0, max_y);
    let x0 = cx.floor() as usize;
    let y0 = cy.floor() as usize;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let tx = cx - x0 as f32;
    let ty = cy - y0 as f32;
    let i00 = (y0 * w + x0) * 4;
    let i10 = (y0 * w + x1) * 4;
    let i01 = (y1 * w + x0) * 4;
    let i11 = (y1 * w + x1) * 4;
    let w00 = (1.0 - tx) * (1.0 - ty);
    let w10 = tx * (1.0 - ty);
    let w01 = (1.0 - tx) * ty;
    let w11 = tx * ty;
    let mut out = [0u8; 4];
    for c in 0..4 {
        let v = buf[i00 + c] as f32 * w00
            + buf[i10 + c] as f32 * w10
            + buf[i01 + c] as f32 * w01
            + buf[i11 + c] as f32 * w11;
        out[c] = v.round().clamp(0.0, 255.0) as u8;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::{Kind, Object};
    use tiny_skia::Color;

    fn px(pm: &Pixmap, x: u32, y: u32) -> (u8, u8, u8, u8) {
        let off = ((y * pm.width() + x) * 4) as usize;
        (
            pm.data()[off],
            pm.data()[off + 1],
            pm.data()[off + 2],
            pm.data()[off + 3],
        )
    }

    #[test]
    fn loupe_magnifies_center_dot_and_preserves_outside() {
        let mut pm = Pixmap::new(100, 100).unwrap();
        pm.fill(Color::from_rgba8(10, 10, 10, 255));
        // 中心 2×2 纯白像素点 (49..51, 49..51)
        for y in 49..51 {
            for x in 49..51 {
                let off = (y * 100 + x) * 4;
                pm.data_mut()[off..off + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        let obj = Object {
            kind: Kind::Loupe {
                center: Point::new(50.0, 50.0),
                radius: 22.0,
                zoom: 2.0,
            },
            style: Style::new([216, 74, 47, 255], 3.0),
        };
        crate::render::draw_object(&mut pm, &obj);

        // 2× 放大后，原本 2×2（4 像素）白点应扩展到更宽的亮斑（至少 12 个亮像素）
        let bright = (44..56)
            .flat_map(|y| (44..56).map(move |x| (x, y)))
            .filter(|&(x, y)| px(&pm, x, y).0 > 120)
            .count();
        assert!(bright >= 12, "2x 放大后中心白斑应明显变大：bright={bright}");
        // 镜头圆外（含阴影与边框余量之外）应完全不变
        assert_eq!(px(&pm, 5, 5), (10, 10, 10, 255), "镜头外像素应保持原样");
        assert_eq!(px(&pm, 94, 94), (10, 10, 10, 255), "右下镜头外像素应保持原样");
    }

    #[test]
    fn loupe_bake_respects_crop_translate() {
        let mut pm = Pixmap::new(80, 80).unwrap();
        pm.fill(Color::from_rgba8(0, 0, 0, 255));
        for y in 39..41 {
            for x in 39..41 {
                let off = (y * 80 + x) * 4;
                pm.data_mut()[off..off + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        let obj = Object {
            kind: Kind::Loupe {
                center: Point::new(140.0, 140.0),
                radius: 18.0,
                zoom: 2.0,
            },
            style: Style::new([255, 0, 0, 255], 2.0),
        };
        crate::render::bake_objects(&mut pm, &[obj], (100, 100));
        assert!(px(&pm, 38, 39).0 > 120, "烘焙平移后白点应向四周放大");
        assert_eq!(px(&pm, 2, 2), (0, 0, 0, 255), "镜头外应保持黑色");
    }

    /// 源圆与镜头圆分离时应绘制连接线像素，重叠或同心时应省略连接线。
    #[test]
    fn loupe_connector_paints_when_offset_and_omits_when_overlapping() {
        let style = Style::new([217, 119, 87, 255], 3.0);

        // 分离态（dist = 120 > source_r(12) + lens_r(24) = 36）：中点 (90, 60) 应画出连接线
        for bg in [(12u8, 12, 12), (248u8, 248, 248)] {
            let mut pm = Pixmap::new(200, 120).unwrap();
            pm.fill(Color::from_rgba8(bg.0, bg.1, bg.2, 255));
            // 在源中心放一个高对比点，确认分离态镜头正确放大源区
            let dot = if bg.0 < 128 { 255u8 } else { 0u8 };
            for y in 59..61 {
                for x in 29..31 {
                    let off = (y * 200 + x) * 4;
                    pm.data_mut()[off..off + 4].copy_from_slice(&[dot, dot, dot, 255]);
                }
            }
            draw_loupe_with_source(
                &mut pm,
                Point::new(30.0, 60.0),
                Point::new(150.0, 60.0),
                24.0,
                2.0,
                &style,
                Transform::identity(),
            );
            let mid = px(&pm, 90, 60);
            assert_ne!(
                (mid.0, mid.1, mid.2),
                bg,
                "底色 {bg:?} 下源圆与镜头圆分离时连接线中点应被绘制：got={mid:?}"
            );
            // 镜头中心应采样并放大了源中心点
            let lens_mid = px(&pm, 150, 60);
            assert_ne!(
                (lens_mid.0, lens_mid.1, lens_mid.2),
                bg,
                "分离镜头内部应放大源中心内容：got={lens_mid:?}"
            );
            // 远离源圆、连接线和镜头的角落像素应保持原样
            assert_eq!(px(&pm, 5, 5), (bg.0, bg.1, bg.2, 255));
        }

        // 重叠态（dist = 20 <= source_r(12) + lens_r(24) = 36）：连接线应被省略
        let mut overlap = Pixmap::new(140, 100).unwrap();
        overlap.fill(Color::from_rgba8(24, 24, 24, 255));
        assert!(
            !draw_loupe_connector(&mut overlap, (60.0, 50.0), 12.0, (80.0, 50.0), 24.0, style.color),
            "两圆重叠时不应绘制连接线"
        );
        assert!(
            !draw_loupe_connector(&mut overlap, (60.0, 50.0), 12.0, (60.0, 50.0), 24.0, style.color),
            "同心时不应绘制连接线"
        );
        assert_eq!(px(&overlap, 70, 50), (24, 24, 24, 255), "省略连接线时像素应保持原样");
    }
}
