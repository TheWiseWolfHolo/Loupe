// SPDX-License-Identifier: GPL-3.0-only
//! 纯 Rust 离线二维码识别（rqrr）：从 RGBA 像素图直接转亮度扫描，零额外解码依赖。

use tiny_skia::Pixmap;

use super::QrResult;

/// 扫描图像中的所有二维码并返回内容与四角坐标。
pub fn decode(pixmap: &Pixmap) -> Vec<QrResult> {
    let w = pixmap.width() as usize;
    let h = pixmap.height() as usize;
    if w < 16 || h < 16 {
        return Vec::new();
    }
    let data = pixmap.data();
    let mut img = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| {
        let off = (y * w + x) * 4;
        let a = data[off + 3] as u32;
        if a == 0 {
            return 255;
        }
        // 透明区域按白底合成，避免透明背景二维码误判为黑块
        let blend = |c: u8| (c as u32 * a + 255 * (255 - a)) / 255;
        let r = blend(data[off]);
        let g = blend(data[off + 1]);
        let b = blend(data[off + 2]);
        ((r * 77 + g * 150 + b * 29) >> 8) as u8
    });

    let mut out = Vec::new();
    for grid in img.detect_grids() {
        if let Ok((_, text)) = grid.decode() {
            let trimmed = text.trim().to_string();
            if trimmed.is_empty() {
                continue;
            }
            let quad = [
                [grid.bounds[0].x as f32, grid.bounds[0].y as f32],
                [grid.bounds[1].x as f32, grid.bounds[1].y as f32],
                [grid.bounds[2].x as f32, grid.bounds[2].y as f32],
                [grid.bounds[3].x as f32, grid.bounds[3].y as f32],
            ];
            let is_url = trimmed.starts_with("https://") || trimmed.starts_with("http://");
            out.push(QrResult {
                text: trimmed,
                quad,
                is_url,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_image_has_no_qr_and_does_not_panic() {
        let mut p = Pixmap::new(64, 64).unwrap();
        p.fill(tiny_skia::Color::WHITE);
        assert!(decode(&p).is_empty());
    }

    #[test]
    fn tiny_image_returns_empty() {
        let p = Pixmap::new(8, 8).unwrap();
        assert!(decode(&p).is_empty());
    }
}
