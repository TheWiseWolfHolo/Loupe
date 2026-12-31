// SPDX-License-Identifier: GPL-3.0-only
//! 贴图几何变换：顺时针 / 逆时针旋转 90°、水平翻转、垂直翻转。
//! 纯像素变换直接作用于干净内容图 `raw`，随后重烘焙边框并保持当前缩放与窗口中心。

use tiny_skia::{IntSize, Pixmap};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowPos};

use super::border;
use super::dib::window_center;
use super::fx::apply_color_fx;
use super::window::PinWindow;
use super::zoom::TIMER_FINAL;

/// 贴图变换类型。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum TransformKind {
    RotateCw,
    RotateCcw,
    FlipH,
    FlipV,
}

/// 顺时针旋转 90°：`(x, y) -> (h - 1 - y, x)`，输出尺寸 `(h, w)`。
pub(super) fn rotate_cw(src: &Pixmap) -> Option<Pixmap> {
    let (w, h) = (src.width() as usize, src.height() as usize);
    let mut out = vec![0u8; w * h * 4];
    let s = src.data();
    for y in 0..h {
        for x in 0..w {
            let so = (y * w + x) * 4;
            let dx = h - 1 - y;
            let dy = x;
            let doff = (dy * h + dx) * 4;
            out[doff..doff + 4].copy_from_slice(&s[so..so + 4]);
        }
    }
    Pixmap::from_vec(out, IntSize::from_wh(h as u32, w as u32)?)
}

/// 逆时针旋转 90°：`(x, y) -> (y, w - 1 - x)`，输出尺寸 `(h, w)`。
pub(super) fn rotate_ccw(src: &Pixmap) -> Option<Pixmap> {
    let (w, h) = (src.width() as usize, src.height() as usize);
    let mut out = vec![0u8; w * h * 4];
    let s = src.data();
    for y in 0..h {
        for x in 0..w {
            let so = (y * w + x) * 4;
            let dx = y;
            let dy = w - 1 - x;
            let doff = (dy * h + dx) * 4;
            out[doff..doff + 4].copy_from_slice(&s[so..so + 4]);
        }
    }
    Pixmap::from_vec(out, IntSize::from_wh(h as u32, w as u32)?)
}

/// 水平镜像翻转：`(x, y) -> (w - 1 - x, y)`。
pub(super) fn flip_h(src: &Pixmap) -> Option<Pixmap> {
    let (w, h) = (src.width() as usize, src.height() as usize);
    let mut out = vec![0u8; w * h * 4];
    let s = src.data();
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let so = (row + x) * 4;
            let doff = (row + (w - 1 - x)) * 4;
            out[doff..doff + 4].copy_from_slice(&s[so..so + 4]);
        }
    }
    Pixmap::from_vec(out, IntSize::from_wh(w as u32, h as u32)?)
}

/// 垂直镜像翻转：`(x, y) -> (x, h - 1 - y)`。
pub(super) fn flip_v(src: &Pixmap) -> Option<Pixmap> {
    let (w, h) = (src.width() as usize, src.height() as usize);
    let row_bytes = w * 4;
    let mut out = vec![0u8; w * h * 4];
    let s = src.data();
    for y in 0..h {
        let src_row = &s[y * row_bytes..(y + 1) * row_bytes];
        let dy = h - 1 - y;
        out[dy * row_bytes..(dy + 1) * row_bytes].copy_from_slice(src_row);
    }
    Pixmap::from_vec(out, IntSize::from_wh(w as u32, h as u32)?)
}

impl PinWindow {
    /// 对贴图应用旋转或翻转：更新几何底图 `geo_raw` 并叠加当前色彩滤镜，保持缩放倍率与窗口屏幕中心不动。
    pub(super) fn apply_transform(&mut self, kind: TransformKind) {
        self.clear_ocr();
        let next_geo = match kind {
            TransformKind::RotateCw => rotate_cw(&self.geo_raw),
            TransformKind::RotateCcw => rotate_ccw(&self.geo_raw),
            TransformKind::FlipH => flip_h(&self.geo_raw),
            TransformKind::FlipV => flip_v(&self.geo_raw),
        };
        let Some(next_geo) = next_geo else { return };
        let Some(next_raw) = apply_color_fx(&next_geo, &self.fx) else {
            return;
        };
        let Some((next_orig, next_pad)) = border::frame_for_pin(
            &next_raw,
            self.show_border,
            border::min_interactive_frame_px(),
            super::theme_palette(),
        ) else {
            return;
        };
        // 旋转会交换宽高，必须在覆写 `original` 之前读取当前缩放倍率
        let s = self.scale();
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_FINAL);
        }
        self.preview_dirty = false;
        self.roi_crop = None;
        self.pad = next_pad;
        self.source = None;
        self.zoom_request = None;
        self.geo_ops.push(kind);
        self.geo_raw = next_geo;
        self.raw = next_raw;
        self.original = next_orig;
        self.text = None;

        if self.is_collapsed() {
            self.rebuild_collapsed_thumbnail();
            return;
        }
        let Some((win_w, vh)) = self.resync_viewport_for_new_original(s) else {
            return;
        };
        let center = unsafe { window_center(self.hwnd()) };
        let (nx, ny) = Self::clamp_pos_to_work_area(
            center.0 - win_w as i32 / 2,
            center.1 - vh as i32 / 2,
            win_w as i32,
            vh as i32,
            center.0,
            center.1,
        );
        self.move_to.set(Some((nx, ny)));
        unsafe {
            let _ = SetWindowPos(
                self.hwnd(),
                Some(self.topmost_hwnd()),
                nx,
                ny,
                win_w as i32,
                vh as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        let _ = self.rebind();
        self.start_quiet_ocr();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_3x2() -> Pixmap {
        // 3x2，每个像素带唯一颜色标记 [x*50, y*80, x+y, 255]
        let mut p = Pixmap::new(3, 2).unwrap();
        for y in 0..2usize {
            for x in 0..3usize {
                let o = (y * 3 + x) * 4;
                p.data_mut()[o..o + 4].copy_from_slice(&[(x * 50) as u8, (y * 80) as u8, (x + y) as u8, 255]);
            }
        }
        p
    }

    fn px(p: &Pixmap, x: u32, y: u32) -> [u8; 4] {
        let o = (y as usize * p.width() as usize + x as usize) * 4;
        [p.data()[o], p.data()[o + 1], p.data()[o + 2], p.data()[o + 3]]
    }

    #[test]
    fn rotate_cw_and_ccw_are_inverses_and_four_steps_identity() {
        let src = sample_3x2();
        let cw = rotate_cw(&src).unwrap();
        assert_eq!((cw.width(), cw.height()), (2, 3));
        // 原左上 (0,0) → 右上 (1,0)；原右上 (2,0) → 右下 (1,2)
        assert_eq!(px(&cw, 1, 0), px(&src, 0, 0));
        assert_eq!(px(&cw, 1, 2), px(&src, 2, 0));
        assert_eq!(px(&cw, 0, 0), px(&src, 0, 1));

        let back = rotate_ccw(&cw).unwrap();
        assert_eq!((back.width(), back.height()), (3, 2));
        assert_eq!(back.data(), src.data());

        let mut cur = src.clone();
        for _ in 0..4 {
            cur = rotate_cw(&cur).unwrap();
        }
        assert_eq!(cur.data(), src.data());
    }

    #[test]
    fn flips_mirror_and_are_involutions() {
        let src = sample_3x2();
        let fh = flip_h(&src).unwrap();
        assert_eq!(px(&fh, 0, 0), px(&src, 2, 0));
        assert_eq!(px(&fh, 2, 1), px(&src, 0, 1));
        assert_eq!(flip_h(&fh).unwrap().data(), src.data());

        let fv = flip_v(&src).unwrap();
        assert_eq!(px(&fv, 1, 0), px(&src, 1, 1));
        assert_eq!(flip_v(&fv).unwrap().data(), src.data());
    }
}
