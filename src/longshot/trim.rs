// SPDX-License-Identifier: GPL-3.0-only
//! 长截图可选纯色边距自动裁剪：
//! 检测四边（上、下、左、右）像素全部落在边缘色 `tol <= 6` 容差内的纯色边距，
//! 保留 2px 呼吸留白后裁掉冗余纯色外框；若图整体平坦或裁后小于最小保留尺寸则安全放弃裁剪。

use tiny_skia::{IntSize, Pixmap};

/// 默认纯色边缘容差（单通道最大绝对差）。
pub const DEFAULT_SOLID_MARGIN_TOL: u8 = 6;
/// 允许的最大纯色容差上限，防止把柔和渐变或低对比内容误判为纯色边。
const MAX_SOLID_TOL: u8 = 6;
/// 裁剪后四边各保留的呼吸留白像素数。
const BREATHING_INSET: u32 = 2;
/// 长截图收尾默认最小保留宽高（像素）。
pub const DEFAULT_MIN_KEEP_DIM: u32 = 32;

#[inline]
fn within_tol(a: &[u8], b: &[u8], tol: u8) -> bool {
    a[0].abs_diff(b[0]) <= tol && a[1].abs_diff(b[1]) <= tol && a[2].abs_diff(b[2]) <= tol && a[3].abs_diff(b[3]) <= tol
}

#[inline]
fn pixel_at(data: &[u8], w: usize, x: u32, y: u32) -> &[u8] {
    let off = (y as usize * w + x as usize) * 4;
    &data[off..off + 4]
}

fn row_is_solid(data: &[u8], w: u32, y: u32, ref_px: &[u8], tol: u8) -> bool {
    let stride = w as usize * 4;
    let row = &data[y as usize * stride..(y as usize + 1) * stride];
    row.as_chunks::<4>().0.iter().all(|px| within_tol(px, ref_px, tol))
}

fn col_is_solid(data: &[u8], w: usize, x: u32, y0: u32, y1: u32, ref_px: &[u8], tol: u8) -> bool {
    for y in y0..y1 {
        if !within_tol(pixel_at(data, w, x, y), ref_px, tol) {
            return false;
        }
    }
    true
}

/// 裁剪四周均匀纯色边距：
/// - `tol` 自动钳制在 `<= 6`；
/// - 分别从上、下、左、右向内扫描，直到遇到与边色差超过 `tol` 的内容行/列；
/// - 每侧裁剪保留 2px 呼吸留白；
/// - 若整图纯色平坦或裁剪后宽/高小于 `min_keep_w` / `min_keep_h`，原样返回副本。
pub fn trim_solid_margins(pm: &Pixmap, tol: u8, min_keep_w: u32, min_keep_h: u32) -> Pixmap {
    let w = pm.width();
    let h = pm.height();
    if w == 0 || h == 0 {
        return pm.clone();
    }
    let eff_tol = tol.min(MAX_SOLID_TOL);
    let data = pm.data();
    let w_usize = w as usize;

    // 1) 上边缘扫描
    let top_ref = pixel_at(data, w_usize, 0, 0);
    let mut top = 0u32;
    while top < h && row_is_solid(data, w, top, top_ref, eff_tol) {
        top += 1;
    }
    // 整张图都是单一纯色，安全不裁剪
    if top >= h {
        return pm.clone();
    }

    // 2) 下边缘扫描
    let bot_ref = pixel_at(data, w_usize, 0, h - 1);
    let mut bottom = 0u32;
    let max_bottom = h - top;
    while bottom < max_bottom && row_is_solid(data, w, h - 1 - bottom, bot_ref, eff_tol) {
        bottom += 1;
    }

    let y0 = top.saturating_sub(BREATHING_INSET);
    let y1 = h.saturating_sub(bottom.saturating_sub(BREATHING_INSET));
    if y1 <= y0 {
        return pm.clone();
    }

    // 3) 左边缘扫描（在纵向有效带内）
    let left_ref = pixel_at(data, w_usize, 0, y0);
    let mut left = 0u32;
    while left < w && col_is_solid(data, w_usize, left, y0, y1, left_ref, eff_tol) {
        left += 1;
    }
    if left >= w {
        return pm.clone();
    }

    // 4) 右边缘扫描（在纵向有效带内）
    let right_ref = pixel_at(data, w_usize, w - 1, y0);
    let mut right = 0u32;
    let max_right = w - left;
    while right < max_right && col_is_solid(data, w_usize, w - 1 - right, y0, y1, right_ref, eff_tol) {
        right += 1;
    }

    let x0 = left.saturating_sub(BREATHING_INSET);
    let x1 = w.saturating_sub(right.saturating_sub(BREATHING_INSET));
    let crop_w = x1.saturating_sub(x0);
    let crop_h = y1.saturating_sub(y0);

    if crop_w < min_keep_w || crop_h < min_keep_h || (x0 == 0 && y0 == 0 && x1 == w && y1 == h) {
        return pm.clone();
    }

    let dst_stride = crop_w as usize * 4;
    let src_stride = w_usize * 4;
    let mut out = vec![0u8; dst_stride * crop_h as usize];
    for row in 0..crop_h as usize {
        let src_off = (y0 as usize + row) * src_stride + x0 as usize * 4;
        let dst_off = row * dst_stride;
        out[dst_off..dst_off + dst_stride].copy_from_slice(&data[src_off..src_off + dst_stride]);
    }
    IntSize::from_wh(crop_w, crop_h)
        .and_then(|sz| Pixmap::from_vec(out, sz))
        .unwrap_or_else(|| pm.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::Color;

    fn make_framed_pixmap(w: u32, h: u32, bg: [u8; 4], margin: (u32, u32, u32, u32)) -> Pixmap {
        let mut pm = Pixmap::new(w, h).unwrap();
        pm.fill(Color::from_rgba8(bg[0], bg[1], bg[2], bg[3]));
        let (ml, mt, mr, mb) = margin;
        let data = pm.data_mut();
        for y in mt..h.saturating_sub(mb) {
            for x in ml..w.saturating_sub(mr) {
                let off = ((y * w + x) * 4) as usize;
                data[off] = ((x * 7 + y * 5) % 200 + 30) as u8;
                data[off + 1] = ((x * 3 + y * 11) % 200 + 30) as u8;
                data[off + 2] = ((x * 13 + y * 2) % 200 + 30) as u8;
                data[off + 3] = 255;
            }
        }
        pm
    }

    #[test]
    fn trims_solid_white_and_dark_margins_with_2px_breathing_inset() {
        // 白色纯边距：200x180，四周留白 (20, 30, 16, 24) -> 内容 164x126，加左右上下各 2px 留白 = 168x130
        let white = make_framed_pixmap(200, 180, [255, 255, 255, 255], (20, 30, 16, 24));
        let trimmed = trim_solid_margins(&white, 6, 32, 32);
        assert_eq!((trimmed.width(), trimmed.height()), (168, 130));
        // 保留了 2px 白色呼吸留白
        assert_eq!(&trimmed.data()[0..4], &[255, 255, 255, 255]);

        // 深色纯边距带轻微抖动（±3 在 tol=6 内）
        let mut dark = make_framed_pixmap(160, 140, [24, 24, 24, 255], (18, 22, 18, 22));
        for y in 0..22u32 {
            for x in 0..160u32 {
                let off = ((y * 160 + x) * 4) as usize;
                let jitter = ((x + y) % 4) as u8;
                dark.data_mut()[off] = 24 + jitter;
                dark.data_mut()[off + 1] = 24 + jitter;
                dark.data_mut()[off + 2] = 24 + jitter;
            }
        }
        let trimmed_dark = trim_solid_margins(&dark, 6, 32, 32);
        assert_eq!((trimmed_dark.width(), trimmed_dark.height()), (128, 100));
    }

    #[test]
    fn preserves_textured_content_and_respects_tol_cap() {
        // 纹理贴满四边：尺寸与像素应完全不变
        let textured = make_framed_pixmap(120, 100, [255, 255, 255, 255], (0, 0, 0, 0));
        let out = trim_solid_margins(&textured, 6, 32, 32);
        assert_eq!((out.width(), out.height()), (120, 100));
        assert_eq!(out.data(), textured.data());

        // 即使调用方传入 tol=30，也钳制在 <= 6：差值为 12 的柔渐变边不会被误裁
        let mut grad = make_framed_pixmap(120, 100, [240, 240, 240, 255], (20, 20, 20, 20));
        for x in 0..120u32 {
            let off = x as usize * 4;
            grad.data_mut()[off] = if x % 2 == 0 { 240 } else { 228 };
        }
        let out_grad = trim_solid_margins(&grad, 30, 32, 32);
        // 顶边第 0 行像素变化达 12 > 6，顶边不得被裁掉
        assert_eq!(out_grad.height(), 100 - 18, "仅底边应被裁掉，顶边渐变差 12 不得误裁");
    }

    #[test]
    fn flat_image_and_below_min_keep_are_safe_noops() {
        let mut flat = Pixmap::new(100, 100).unwrap();
        flat.fill(Color::from_rgba8(245, 245, 245, 255));
        let out_flat = trim_solid_margins(&flat, 6, 32, 32);
        assert_eq!((out_flat.width(), out_flat.height()), (100, 100));
        assert_eq!(out_flat.data(), flat.data());

        // 内容只剩 16x16（加留白 20x20），低于 min_keep 48x48 -> 拒绝裁剪
        let tiny_content = make_framed_pixmap(120, 120, [255, 255, 255, 255], (52, 52, 52, 52));
        let out_refused = trim_solid_margins(&tiny_content, 6, 48, 48);
        assert_eq!((out_refused.width(), out_refused.height()), (120, 120));
        assert_eq!(out_refused.data(), tiny_content.data());
    }
}
