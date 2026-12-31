// SPDX-License-Identifier: GPL-3.0-only
//! 纯 Rust 本地水印渲染引擎：
//! 支持模板变量展开（日期、时间、用户名）、离屏单次字形栅格化印章、
//! 斜向平铺网格与七点锚位布局，经 `tiny_skia` 高效合成到目标像素图。

use tiny_skia::{BlendMode, FillRule, FilterQuality, Mask, PathBuilder, Pixmap, PixmapPaint, Rect, Transform};

use crate::editor::Point;
use crate::output::quick::{TimeParts, render_vars};
use crate::render::text::{self, FontSpec};

/// 水印排布模式：全图斜向平铺，或固定七锚位单点水印。
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WatermarkLayout {
    Tiled { angle_deg: f32, gap_x: f32, gap_y: f32 },
    Anchor(WatermarkAnchor),
}

/// 单点水印锚定位置。
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatermarkAnchor {
    TopLeft,
    TopCenter,
    TopRight,
    Center,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

/// 水印渲染规格。
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq)]
pub struct WatermarkSpec {
    pub text: String,
    pub layout: WatermarkLayout,
    pub color: [u8; 4],
    pub opacity: f32,
    pub font_size: f32,
    pub margin: f32,
}

impl Default for WatermarkSpec {
    fn default() -> Self {
        Self {
            text: "Loupe $yyyy-MM-dd$".to_string(),
            layout: WatermarkLayout::Tiled {
                angle_deg: -30.0,
                gap_x: 72.0,
                gap_y: 56.0,
            },
            color: [128, 128, 128, 255],
            opacity: 0.25,
            font_size: 24.0,
            margin: 16.0,
        }
    }
}

/// 展开水印文本模板变量：
/// 支持 `$yyyy-MM-dd$`、`$HH:mm:ss$` 等时间表达式，以及 `{date}`、`{time}`、`{user}`。
#[allow(dead_code)]
pub fn expand_watermark_text(template: &str) -> String {
    let t = TimeParts::now();
    let user = std::env::var("USERNAME").unwrap_or_default();
    expand_watermark_text_with(template, &t, &user)
}

/// 确定性模板展开（便于单测断言）。
pub(crate) fn expand_watermark_text_with(template: &str, t: &TimeParts, user: &str) -> String {
    let date = format!("{:04}-{:02}-{:02}", t.y, t.mo, t.d);
    let time = format!("{:02}:{:02}:{:02}", t.h, t.mi, t.s);
    render_vars(template, t)
        .replace("{date}", &date)
        .replace("{time}", &time)
        .replace("{user}", user)
}

/// 在 `clip_rect`（`(x0, y0, x1, y1)` 半开区间）内渲染水印到 `pixmap`。
/// 仅栅格化一次字形印章，平铺时通过 `Transform` 复用到网格每个位置。
#[allow(dead_code)]
pub fn render_watermark(pixmap: &mut Pixmap, clip_rect: (i32, i32, i32, i32), spec: &WatermarkSpec) {
    let opacity = spec.opacity.clamp(0.0, 1.0);
    if opacity <= 0.0 || spec.color[3] == 0 || !spec.font_size.is_finite() || spec.font_size <= 0.0 {
        return;
    }
    let expanded = expand_watermark_text(&spec.text);
    if expanded.trim().is_empty() {
        return;
    }

    let (pw, ph) = (pixmap.width() as i32, pixmap.height() as i32);
    let cx0 = clip_rect.0.clamp(0, pw);
    let cy0 = clip_rect.1.clamp(0, ph);
    let cx1 = clip_rect.2.clamp(0, pw);
    let cy1 = clip_rect.3.clamp(0, ph);
    if cx1 <= cx0 || cy1 <= cy0 {
        return;
    }

    let font_size = spec.font_size.clamp(6.0, 256.0);
    let font_spec = FontSpec::new(font_size);
    let (tw, th) = text::measure(&expanded, &font_spec);
    let Some((stamp, pad)) = render_text_stamp(&expanded, &font_spec, tw, th, spec.color) else {
        return;
    };

    // clip_rect 严格小于画布时构造裁剪遮罩，确保旋转印章不溢出边界
    let clip_mask = if cx0 > 0 || cy0 > 0 || cx1 < pw || cy1 < ph {
        build_clip_mask(pixmap.width(), pixmap.height(), (cx0, cy0, cx1, cy1))
    } else {
        None
    };

    let paint = PixmapPaint {
        opacity,
        blend_mode: BlendMode::SourceOver,
        quality: FilterQuality::Bilinear,
    };

    match spec.layout {
        WatermarkLayout::Anchor(anchor) => {
            let margin = spec.margin.max(0.0);
            let rw = (cx1 - cx0) as f32;
            let rh = (cy1 - cy0) as f32;
            let x = match anchor {
                WatermarkAnchor::TopLeft | WatermarkAnchor::BottomLeft => cx0 as f32 + margin,
                WatermarkAnchor::TopCenter | WatermarkAnchor::Center | WatermarkAnchor::BottomCenter => {
                    cx0 as f32 + (rw - tw) * 0.5
                }
                WatermarkAnchor::TopRight | WatermarkAnchor::BottomRight => cx1 as f32 - margin - tw,
            };
            let y = match anchor {
                WatermarkAnchor::TopLeft | WatermarkAnchor::TopCenter | WatermarkAnchor::TopRight => {
                    cy0 as f32 + margin
                }
                WatermarkAnchor::Center => cy0 as f32 + (rh - th) * 0.5,
                WatermarkAnchor::BottomLeft | WatermarkAnchor::BottomCenter | WatermarkAnchor::BottomRight => {
                    cy1 as f32 - margin - th
                }
            };
            let tr = Transform::from_translate(x - pad as f32, y - pad as f32);
            pixmap.draw_pixmap(0, 0, stamp.as_ref(), &paint, tr, clip_mask.as_ref());
        }
        WatermarkLayout::Tiled {
            angle_deg,
            gap_x,
            gap_y,
        } => {
            let rw = (cx1 - cx0) as f32;
            let rh = (cy1 - cy0) as f32;
            let mid_x = cx0 as f32 + rw * 0.5;
            let mid_y = cy0 as f32 + rh * 0.5;

            let step_x = (tw + gap_x.max(8.0)).max(24.0);
            let step_y = (th + gap_y.max(8.0)).max(24.0);
            let sw = stamp.width() as f32;
            let sh = stamp.height() as f32;
            let half_sw = sw * 0.5;
            let half_sh = sh * 0.5;
            let stamp_radius = half_sw.hypot(half_sh);

            let diag = 0.5 * rw.hypot(rh) + stamp_radius;
            let cols = (diag / step_x).ceil() as i32 + 1;
            let rows = (diag / step_y).ceil() as i32 + 1;

            let rad = angle_deg.to_radians();
            let (sin_a, cos_a) = rad.sin_cos();
            let bound_x = rw * 0.5 + stamp_radius;
            let bound_y = rh * 0.5 + stamp_radius;

            for row in -rows..=rows {
                let ly = row as f32 * step_y;
                // 奇数行错位半步，形成均衡砖墙平铺视觉
                let stagger = if row.rem_euclid(2) == 1 { step_x * 0.5 } else { 0.0 };
                for col in -cols..=cols {
                    let lx = col as f32 * step_x + stagger;
                    // 快速视口剔除：只绘制与 clip_rect 相交的旋转单元
                    let wx = cos_a * lx - sin_a * ly;
                    let wy = sin_a * lx + cos_a * ly;
                    if wx.abs() > bound_x || wy.abs() > bound_y {
                        continue;
                    }
                    let tr = Transform::from_translate(-half_sw, -half_sh)
                        .post_translate(lx, ly)
                        .post_rotate(angle_deg)
                        .post_translate(mid_x, mid_y);
                    pixmap.draw_pixmap(0, 0, stamp.as_ref(), &paint, tr, clip_mask.as_ref());
                }
            }
        }
    }
}

/// 离屏栅格化文字印章并转换为严格预乘 RGBA，消除抗锯齿边缘黑边。
fn render_text_stamp(text: &str, spec: &FontSpec, tw: f32, th: f32, color: [u8; 4]) -> Option<(Pixmap, u32)> {
    let pad = (crate::editor::text::pad(spec.size).ceil() as u32).max(4);
    let sw = (tw.ceil() as u32 + pad * 2).max(4);
    let sh = (th.ceil() as u32 + pad * 2).max(4);
    let mut stamp = Pixmap::new(sw, sh)?;

    // 以纯白绘制到全零画布：text::draw 写入 d[0] = cov，精确保留 DirectWrite 抗锯齿覆盖度
    text::draw(
        &mut stamp,
        Point::new(pad as f32, pad as f32),
        text,
        spec,
        [255, 255, 255, 255],
        Transform::identity(),
    );

    let [cr, cg, cb, ca] = color;
    for px in stamp.data_mut().as_chunks_mut::<4>().0 {
        let cov = px[0] as u32;
        if cov == 0 {
            px.copy_from_slice(&[0, 0, 0, 0]);
        } else {
            let a = (cov * ca as u32 + 127) / 255;
            px[0] = ((cr as u32 * a + 127) / 255) as u8;
            px[1] = ((cg as u32 * a + 127) / 255) as u8;
            px[2] = ((cb as u32 * a + 127) / 255) as u8;
            px[3] = a as u8;
        }
    }
    Some((stamp, pad))
}

/// 构造矩形裁剪遮罩。
fn build_clip_mask(w: u32, h: u32, clip: (i32, i32, i32, i32)) -> Option<Mask> {
    let rect = Rect::from_ltrb(clip.0 as f32, clip.1 as f32, clip.2 as f32, clip.3 as f32)?;
    let mut pb = PathBuilder::new();
    pb.push_rect(rect);
    let path = pb.finish()?;
    let mut mask = Mask::new(w, h)?;
    mask.fill_path(&path, FillRule::Winding, false, Transform::identity());
    Some(mask)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count_changed_in(pm: &Pixmap, x0: u32, y0: u32, x1: u32, y1: u32, bg: [u8; 4]) -> usize {
        let w = pm.width();
        let data = pm.data();
        let mut changed = 0;
        for y in y0..y1 {
            for x in x0..x1 {
                let off = ((y * w + x) * 4) as usize;
                if data[off..off + 4] != bg {
                    changed += 1;
                }
            }
        }
        changed
    }

    #[test]
    fn template_expansion_handles_date_time_and_user() {
        let t = TimeParts {
            y: 2026,
            mo: 11,
            d: 22,
            h: 9,
            mi: 5,
            s: 42,
            unix_ms: 1_763_000_000_000,
        };
        let got = expand_watermark_text_with("内部资料 $yyyy-MM-dd$ $HH:mm:ss$ | {date} {time} @{user}", &t, "Alice");
        assert_eq!(got, "内部资料 2026-11-22 09:05:42 | 2026-11-22 09:05:42 @Alice");

        let live = expand_watermark_text("Loupe {date} {time}");
        assert!(!live.contains("{date}") && !live.contains("{time}"), "{live}");
    }

    #[test]
    fn tiled_watermark_covers_canvas_and_respects_clip_rect() {
        let bg = [20u8, 20, 24, 255];
        let mut pm = Pixmap::new(400, 300).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(bg[0], bg[1], bg[2], bg[3]));

        let spec = WatermarkSpec {
            text: "CONFIDENTIAL".to_string(),
            layout: WatermarkLayout::Tiled {
                angle_deg: -30.0,
                gap_x: 48.0,
                gap_y: 48.0,
            },
            color: [255, 255, 255, 255],
            opacity: 0.5,
            font_size: 20.0,
            margin: 12.0,
        };
        // 裁剪到内部区域 (40, 30) - (360, 270)
        render_watermark(&mut pm, (40, 30, 360, 270), &spec);

        // 四个象限均应出现平铺水印着墨
        assert!(count_changed_in(&pm, 40, 30, 200, 150, bg) > 20, "左上象限应有平铺水印");
        assert!(
            count_changed_in(&pm, 200, 30, 360, 150, bg) > 20,
            "右上象限应有平铺水印"
        );
        assert!(
            count_changed_in(&pm, 40, 150, 200, 270, bg) > 20,
            "左下象限应有平铺水印"
        );
        assert!(
            count_changed_in(&pm, 200, 150, 360, 270, bg) > 20,
            "右下象限应有平铺水印"
        );

        // 裁剪区域外的边框必须零污染
        assert_eq!(count_changed_in(&pm, 0, 0, 400, 30, bg), 0, "上边界外不应有水印");
        assert_eq!(count_changed_in(&pm, 0, 270, 400, 300, bg), 0, "下边界外不应有水印");
        assert_eq!(count_changed_in(&pm, 0, 0, 40, 300, bg), 0, "左边界外不应有水印");
        assert_eq!(count_changed_in(&pm, 360, 0, 400, 300, bg), 0, "右边界外不应有水印");
    }

    #[test]
    fn all_seven_anchors_render_inside_expected_region() {
        let bg = [0u8, 0, 0, 255];
        let cases = [
            (WatermarkAnchor::TopLeft, (0, 0, 200, 100)),
            (WatermarkAnchor::TopCenter, (100, 0, 300, 100)),
            (WatermarkAnchor::TopRight, (200, 0, 400, 100)),
            (WatermarkAnchor::Center, (100, 100, 300, 200)),
            (WatermarkAnchor::BottomLeft, (0, 200, 200, 300)),
            (WatermarkAnchor::BottomCenter, (100, 200, 300, 300)),
            (WatermarkAnchor::BottomRight, (200, 200, 400, 300)),
        ];

        for (anchor, (rx0, ry0, rx1, ry1)) in cases {
            let mut pm = Pixmap::new(400, 300).unwrap();
            pm.fill(tiny_skia::Color::from_rgba8(bg[0], bg[1], bg[2], bg[3]));

            let spec = WatermarkSpec {
                text: "Loupe 水印".to_string(),
                layout: WatermarkLayout::Anchor(anchor),
                color: [255, 255, 255, 255],
                opacity: 0.8,
                font_size: 20.0,
                margin: 12.0,
            };
            render_watermark(&mut pm, (0, 0, 400, 300), &spec);

            let hit = count_changed_in(&pm, rx0, ry0, rx1, ry1, bg);
            assert!(hit > 20, "锚位 {anchor:?} 在目标区域内应有明显像素变化：hit={hit}");
        }
    }
}
