// SPDX-License-Identifier: GPL-3.0-only
//! 截图后处理美化（圆角卡片 + 柔和多层阴影 + Claude Editorial 暖色底板）：
//! 用于复制、贴图、保存与快速保存时输出精致演示卡片，不改变 OCR 识别源图。

use tiny_skia::{
    Color, FillRule, FilterQuality, Mask, Paint, Path, PathBuilder, Pixmap, PixmapPaint, Rect, Stroke, Transform,
};

/// 美化输出配置：圆角半径 `0..=100`、四周留白像素与阴影开关。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BeautifyConfig {
    pub enabled: bool,
    pub radius: u32,
    pub padding: u32,
    pub shadow: bool,
}

impl Default for BeautifyConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            radius: 14,
            padding: 24,
            shadow: true,
        }
    }
}

/// 浅色暖纸底板 `#F4F1EA`（Claude Editorial）。
pub const BACKDROP_LIGHT: [u8; 4] = [244, 241, 234, 255];
/// 深色暖炭底板 `#1E1E1C`（Claude Editorial）。
pub const BACKDROP_DARK: [u8; 4] = [30, 30, 28, 255];

/// 对已烘焙的选区图像施加圆角、柔和阴影与暖色衬底；关闭时直接返回原图副本。
pub fn apply_beautify(src: &Pixmap, cfg: &BeautifyConfig, dark_backdrop: bool) -> Pixmap {
    if !cfg.enabled {
        return src.clone();
    }
    let sw = src.width();
    let sh = src.height();
    if sw == 0 || sh == 0 {
        return src.clone();
    }
    let pad = cfg.padding.min(128);
    let out_w = sw.saturating_add(pad * 2);
    let out_h = sh.saturating_add(pad * 2);
    let Some(mut out) = Pixmap::new(out_w, out_h) else {
        return src.clone();
    };

    let bg = if dark_backdrop { BACKDROP_DARK } else { BACKDROP_LIGHT };
    out.fill(Color::from_rgba8(bg[0], bg[1], bg[2], bg[3]));

    let fx = pad as f32;
    let fy = pad as f32;
    let fw = sw as f32;
    let fh = sh as f32;
    let rad = (cfg.radius.min(100) as f32).min(fw.min(fh) * 0.5);

    // 1) 多层柔和阴影（仅在留白足够时绘制，逐层扩散避免硬边阶梯）
    if cfg.shadow && pad >= 4 {
        let scale = (pad as f32 / 24.0).clamp(0.4, 2.0);
        let passes: [(f32, f32, u8); 6] = [
            (13.0, 9.0, 7),
            (9.5, 7.0, 11),
            (6.5, 5.0, 15),
            (4.0, 3.2, 20),
            (2.0, 1.8, 24),
            (0.8, 1.0, 28),
        ];
        for (spread, dy, alpha) in passes {
            let sp = spread * scale;
            let oy = dy * scale;
            let a = if dark_backdrop { alpha.saturating_add(10) } else { alpha };
            if let Some(path) = rounded_rect(
                fx - sp,
                fy - sp * 0.5 + oy,
                fw + sp * 2.0,
                fh + sp * 1.6,
                rad + sp * 0.65,
            ) {
                let mut paint = Paint::default();
                paint.set_color_rgba8(14, 13, 12, a);
                paint.anti_alias = true;
                out.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
            }
        }
    }

    // 2) 圆角抗锯齿裁剪并合成原图
    let mask = if rad >= 0.5 {
        build_rounded_mask(out_w, out_h, fx, fy, fw, fh, rad)
    } else {
        None
    };
    let paint = PixmapPaint {
        opacity: 1.0,
        blend_mode: tiny_skia::BlendMode::SourceOver,
        quality: FilterQuality::Nearest,
    };
    out.draw_pixmap(
        pad as i32,
        pad as i32,
        src.as_ref(),
        &paint,
        Transform::identity(),
        mask.as_ref(),
    );

    // 3) 极细卡片轮廓线，确保浅底白图与深底黑图边缘都干净可辨
    if let Some(path) = rounded_rect(fx + 0.5, fy + 0.5, (fw - 1.0).max(1.0), (fh - 1.0).max(1.0), rad) {
        let mut border = Paint::default();
        if dark_backdrop {
            border.set_color_rgba8(250, 249, 245, 32);
        } else {
            border.set_color_rgba8(20, 20, 19, 24);
        }
        border.anti_alias = true;
        let stroke = Stroke {
            width: 1.0,
            ..Default::default()
        };
        out.stroke_path(&path, &border, &stroke, Transform::identity(), None);
    }

    out
}

fn build_rounded_mask(w: u32, h: u32, x: f32, y: f32, rw: f32, rh: f32, rad: f32) -> Option<Mask> {
    let path = rounded_rect(x, y, rw, rh, rad)?;
    let mut mask = Mask::new(w, h)?;
    mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
    Some(mask)
}

fn rounded_rect(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Option<Path> {
    if w < 1.0 || h < 1.0 {
        return None;
    }
    let (x0, y0, x1, y1) = (x, y, x + w, y + h);
    let r = radius.min(w * 0.5).min(h * 0.5).max(0.0);
    let mut pb = PathBuilder::new();
    if r < 0.5 {
        pb.push_rect(Rect::from_ltrb(x0, y0, x1, y1)?);
        return pb.finish();
    }
    let k = r * 0.552_284_8;
    pb.move_to(x0 + r, y0);
    pb.line_to(x1 - r, y0);
    pb.cubic_to(x1 - r + k, y0, x1, y0 + r - k, x1, y0 + r);
    pb.line_to(x1, y1 - r);
    pb.cubic_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1);
    pb.line_to(x0 + r, y1);
    pb.cubic_to(x0 + r - k, y1, x0, y1 - r + k, x0, y1 - r);
    pb.line_to(x0, y0 + r);
    pb.cubic_to(x0, y0 + r - k, x0 + r - k, y0, x0 + r, y0);
    pb.close();
    pb.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(pm: &Pixmap, x: u32, y: u32) -> [u8; 4] {
        let off = ((y * pm.width() + x) * 4) as usize;
        let d = pm.data();
        [d[off], d[off + 1], d[off + 2], d[off + 3]]
    }

    #[test]
    fn disabled_beautify_returns_exact_copy() {
        let mut src = Pixmap::new(40, 30).unwrap();
        src.fill(Color::from_rgba8(216, 74, 47, 255));
        let out = apply_beautify(&src, &BeautifyConfig::default(), false);
        assert_eq!((out.width(), out.height()), (40, 30));
        assert_eq!(out.data(), src.data());
    }

    #[test]
    fn enabled_beautify_adds_padding_rounded_corners_and_shadow() {
        let mut src = Pixmap::new(80, 60).unwrap();
        src.fill(Color::from_rgba8(216, 74, 47, 255));
        let cfg = BeautifyConfig {
            enabled: true,
            radius: 20,
            padding: 24,
            shadow: true,
        };
        let out = apply_beautify(&src, &cfg, false);
        assert_eq!((out.width(), out.height()), (128, 108));

        // 远端角落应保持 Claude Editorial 浅暖底色
        assert_eq!(px(&out, 1, 1), BACKDROP_LIGHT);
        // 卡片中心应保持原图陶土红
        assert_eq!(px(&out, 64, 54), [216, 74, 47, 255]);
        // 卡片左上角顶点 (24, 24) 被圆角裁切，不应是原图陶土红
        let corner = px(&out, 24, 24);
        assert_ne!(corner, [216, 74, 47, 255], "圆角顶点应被裁掉：{corner:?}");
        // 卡片正下方应存在比纯底色更深的阴影
        let below = px(&out, 64, 88);
        assert!(
            below[0] < BACKDROP_LIGHT[0],
            "卡片下方应有柔和阴影：below={below:?} vs bg={BACKDROP_LIGHT:?}"
        );

        // 深色底板检查
        let dark = apply_beautify(&src, &cfg, true);
        assert_eq!(px(&dark, 1, 1), BACKDROP_DARK);
    }
}
