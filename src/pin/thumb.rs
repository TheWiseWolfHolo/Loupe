// SPDX-License-Identifier: GPL-3.0-only
//! 贴图缩略图折叠模式：把桌面贴图收起为 72×72 圆角方形卡片，双击或按 `R` / `M` 随时还原。
//! 收起后窗口仍保持置顶设置、可拖拽、可右键复制/保存原图（导出直接取未缩小的 `raw`）。

use tiny_skia::{IntSize, Pixmap, Stroke, Transform};
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowPos};

use crate::overlay::geometry::SelRect;
use crate::overlay::shape::{paint_of, rounded_path};

use super::scale;
use super::window::PinWindow;

/// 折叠后缩略图卡片边长（物理像素）。
pub(super) const THUMB_SIZE: u32 = 72;
const THUMB_PAD: u32 = 2;
const THUMB_RADIUS: f32 = 10.0;

/// 折叠前的还原快照。
#[derive(Clone, Copy, Debug)]
pub(super) struct CollapsedState {
    /// 折叠前的显示缩放倍率（相对 `original`）。
    pub(super) scale: f32,
}

/// 从干净 premultiplied 原图生成带圆角与暖陶土描边的方形缩略图卡片。
#[allow(dead_code)]
pub(super) fn build_thumbnail(raw: &Pixmap, size: u32) -> Option<Pixmap> {
    build_thumbnail_roi(raw, None, size)
}

/// 从原图（若设置了右键 ROI 裁切框，则仅截取该 ROI 切片）生成 72×72 圆角方形缩略图卡片。
pub(super) fn build_thumbnail_roi(raw: &Pixmap, roi: Option<(u32, u32, u32, u32)>, size: u32) -> Option<Pixmap> {
    let owned_roi = roi.and_then(|r| super::roi::crop_pixmap_rect(raw, r));
    let src = owned_roi.as_ref().unwrap_or(raw);
    let size = size.max(16);
    let inner = size - THUMB_PAD * 2;
    // 1) 居中裁出最大正方形，保证不拉伸变形
    let (rw, rh) = (src.width(), src.height());
    let side = rw.min(rh);
    let sx = (rw - side) / 2;
    let sy = (rh - side) / 2;
    let mut square = vec![0u8; (side as usize) * (side as usize) * 4];
    for y in 0..side as usize {
        let src_off = ((sy as usize + y) * rw as usize + sx as usize) * 4;
        let dst_off = y * side as usize * 4;
        square[dst_off..dst_off + side as usize * 4].copy_from_slice(&src.data()[src_off..src_off + side as usize * 4]);
    }
    let crop = Pixmap::from_vec(square, IntSize::from_wh(side, side)?)?;
    let resized = scale::resample(&crop, inner, inner)?;

    // 2) 贴到透明画布并按圆角遮罩切出柔和四角
    let mut out = Pixmap::new(size, size)?;
    out.fill(tiny_skia::Color::TRANSPARENT);
    let full = (
        THUMB_PAD as f32,
        THUMB_PAD as f32,
        (THUMB_PAD + inner) as f32,
        (THUMB_PAD + inner) as f32,
    );
    let r = (THUMB_RADIUS - 1.0).min(inner as f32 * 0.5);
    let out_w = size as usize;
    for y in 0..inner as usize {
        let py = (THUMB_PAD as usize + y) as f32 + 0.5;
        for x in 0..inner as usize {
            let px = (THUMB_PAD as usize + x) as f32 + 0.5;
            let cov = corner_coverage(px, py, full, r);
            if cov <= 0.0 {
                continue;
            }
            let so = (y * inner as usize + x) * 4;
            let doff = ((THUMB_PAD as usize + y) * out_w + (THUMB_PAD as usize + x)) * 4;
            let src = &resized.data()[so..so + 4];
            let dst = &mut out.data_mut()[doff..doff + 4];
            if cov >= 0.999 {
                dst.copy_from_slice(src);
            } else {
                for c in 0..4 {
                    dst[c] = (src[c] as f32 * cov).round() as u8;
                }
            }
        }
    }

    // 3) 1.5px 暖陶土描边 + 右下角微型折叠标识点
    let frame = SelRect {
        x: 1,
        y: 1,
        w: size as i32 - 2,
        h: size as i32 - 2,
    };
    if let Some(path) = rounded_path(frame, THUMB_RADIUS) {
        let stroke = Stroke {
            width: 1.5,
            ..Default::default()
        };
        out.stroke_path(
            &path,
            &paint_of(crate::theme::PIN_BORDER),
            &stroke,
            Transform::identity(),
            None,
        );
    }
    let badge = SelRect {
        x: size as i32 - 14,
        y: size as i32 - 14,
        w: 8,
        h: 8,
    };
    if let Some(path) = rounded_path(badge, 4.0) {
        out.fill_path(
            &path,
            &paint_of(crate::theme::PIN_BORDER),
            tiny_skia::FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
    Some(out)
}

/// 点 `(px, py)` 落入圆角矩形 `full = (x0, y0, x1, y1)` 内的抗锯齿覆盖率 `0..=1`。
fn corner_coverage(px: f32, py: f32, full: (f32, f32, f32, f32), r: f32) -> f32 {
    let (x0, y0, x1, y1) = full;
    let dx = (x0 + r - px).max(px - (x1 - r)).max(0.0);
    let dy = (y0 + r - py).max(py - (y1 - r)).max(0.0);
    if dx == 0.0 && dy == 0.0 {
        return 1.0;
    }
    let dist = (dx * dx + dy * dy).sqrt();
    (r + 0.5 - dist).clamp(0.0, 1.0)
}

impl PinWindow {
    pub(super) fn is_collapsed(&self) -> bool {
        self.collapsed.is_some()
    }

    /// 折叠态下内容改变（如旋转/翻转）后重建缩略图。
    pub(super) fn rebuild_collapsed_thumbnail(&mut self) {
        if let Some(thumb) = build_thumbnail_roi(&self.raw, self.roi_crop, THUMB_SIZE) {
            self.scaled = thumb;
            let _ = self.rebind();
        }
    }

    /// 在原图与 72×72 缩略图之间切换，保持窗口左上角锚点不动。
    pub(super) fn toggle_collapse(&mut self) {
        let rect = unsafe {
            let mut r = RECT::default();
            let _ = GetWindowRect(self.hwnd(), &mut r);
            r
        };
        if let Some(state) = self.collapsed.take() {
            let (w, h) = super::zoom::clamped_size_for_pin(
                self.original.width(),
                self.original.height(),
                state.scale,
                self.scroll.height_cap.is_some(),
            );
            if !self.apply_virtual_scale_frame(w, h, false) {
                self.collapsed = Some(state);
                return;
            }
            let (win_w, vh) = self.viewport_window_size();
            let (nx, ny) =
                Self::clamp_pos_to_work_area(rect.left, rect.top, win_w as i32, vh as i32, rect.left, rect.top);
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
            return;
        }

        // 收起前先精修预览缩放并记录倍率
        self.finalize_preview();
        let saved_scale = self.scale();
        let Some(thumb) = build_thumbnail_roi(&self.raw, self.roi_crop, THUMB_SIZE) else {
            return;
        };
        self.collapsed = Some(CollapsedState { scale: saved_scale });
        self.scaled = thumb;
        unsafe {
            let _ = SetWindowPos(
                self.hwnd(),
                Some(self.topmost_hwnd()),
                rect.left,
                rect.top,
                THUMB_SIZE as i32,
                THUMB_SIZE as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        let _ = self.rebind();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_has_exact_size_rounded_corners_and_opaque_center() {
        let mut raw = Pixmap::new(200, 120).unwrap();
        raw.fill(tiny_skia::Color::from_rgba8(60, 120, 200, 255));
        let thumb = build_thumbnail(&raw, THUMB_SIZE).unwrap();
        assert_eq!((thumb.width(), thumb.height()), (THUMB_SIZE, THUMB_SIZE));
        // 极角 (0, 0) 为圆角外透明区
        assert_eq!(thumb.data()[3], 0, "圆角外极角像素应透明");
        // 中心为不透明蓝
        let c = ((THUMB_SIZE / 2) * THUMB_SIZE + (THUMB_SIZE / 2)) as usize * 4;
        assert_eq!(thumb.data()[c + 3], 255);
        assert!(thumb.data()[c + 2] > 180);
    }

    #[test]
    fn thumbnail_roi_uses_selected_slice() {
        let mut raw = Pixmap::new(100, 100).unwrap();
        // 左半纯红，右半纯绿
        for y in 0..100usize {
            for x in 0..100usize {
                let o = (y * 100 + x) * 4;
                if x < 50 {
                    raw.data_mut()[o..o + 4].copy_from_slice(&[220, 20, 20, 255]);
                } else {
                    raw.data_mut()[o..o + 4].copy_from_slice(&[20, 220, 20, 255]);
                }
            }
        }
        let thumb = build_thumbnail_roi(&raw, Some((55, 10, 40, 40)), THUMB_SIZE).unwrap();
        let c = ((THUMB_SIZE / 2) * THUMB_SIZE + (THUMB_SIZE / 2)) as usize * 4;
        assert!(
            thumb.data()[c + 1] > 180 && thumb.data()[c] < 60,
            "ROI 缩略图中心应取绿色右半区"
        );
    }
}
