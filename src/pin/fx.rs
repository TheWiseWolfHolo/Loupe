// SPDX-License-Identifier: GPL-3.0-only
//! 贴图非破坏性色彩滤镜与一键重置：灰度化、反色、亮度调节、重置全部处理。
//! 像素始终以 premultiplied RGBA 语义处理，保持 `0 <= r, g, b <= a` 不变量，
//! 避免半透明边缘色溢或暗边。

use tiny_skia::{IntSize, Pixmap};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowPos};

use super::border;
use super::dib::window_center;
use super::window::PinWindow;
use super::zoom::TIMER_FINAL;

/// 亮度百分比偏移下限。
pub(super) const BRIGHTNESS_MIN: i32 = -80;
/// 亮度百分比偏移上限。
pub(super) const BRIGHTNESS_MAX: i32 = 80;
/// 亮度单步调节幅度（%）。
pub(super) const BRIGHTNESS_STEP: i32 = 10;

/// 非破坏性色彩滤镜参数（叠加在几何变换后的 `geo_raw` 上）。
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(super) struct ColorFx {
    pub(super) grayscale: bool,
    pub(super) invert: bool,
    /// 亮度百分比偏移（`-80..=80`，步进 `10`）。
    pub(super) brightness: i32,
}

impl ColorFx {
    pub(super) fn is_identity(&self) -> bool {
        !self.grayscale && !self.invert && self.brightness == 0
    }

    /// 步进亮度并钳位至 `[-80, 80]`，值实际改变时返回 `true`。
    pub(super) fn adjust_brightness(&mut self, delta: i32) -> bool {
        let next = (self.brightness + delta).clamp(BRIGHTNESS_MIN, BRIGHTNESS_MAX);
        if next == self.brightness {
            return false;
        }
        self.brightness = next;
        true
    }
}

/// 将色彩滤镜非破坏性地应用到 premultiplied RGBA 像素图。
/// 顺序：灰度化（BT.709）→ 反色（`a - c`）→ 亮度（按 `a` 等比偏移并钳至 `0..=a`），
/// 保证反色后按 `+10%` 亮度在视觉上仍为变亮。
pub(super) fn apply_color_fx(src: &Pixmap, fx: &ColorFx) -> Option<Pixmap> {
    if fx.is_identity() {
        return Some(src.clone());
    }
    let mut out = vec![0u8; src.data().len()];
    for (spx, dpx) in src.data().as_chunks::<4>().0.iter().zip(out.as_chunks_mut::<4>().0) {
        let a = spx[3];
        if a == 0 {
            dpx.copy_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        let mut r = spx[0].min(a);
        let mut g = spx[1].min(a);
        let mut b = spx[2].min(a);

        if fx.grayscale {
            // BT.709 luma：权重和为 10000，对 premultiplied 通道线性成立且结果 <= a
            let luma = ((2126 * r as u32 + 7152 * g as u32 + 722 * b as u32 + 5000) / 10_000) as u8;
            let luma = luma.min(a);
            r = luma;
            g = luma;
            b = luma;
        }
        if fx.invert {
            // straight (255 - C) * (a / 255) == a - c
            r = a - r;
            g = a - g;
            b = a - b;
        }
        if fx.brightness != 0 {
            // straight 偏移 (255 * pct / 100) * (a / 255) == a * pct / 100
            let ai = a as i32;
            let delta = if fx.brightness > 0 {
                (ai * fx.brightness + 50) / 100
            } else {
                -((ai * (-fx.brightness) + 50) / 100)
            };
            r = (r as i32 + delta).clamp(0, ai) as u8;
            g = (g as i32 + delta).clamp(0, ai) as u8;
            b = (b as i32 + delta).clamp(0, ai) as u8;
        }
        dpx[0] = r;
        dpx[1] = g;
        dpx[2] = b;
        dpx[3] = a;
    }
    Pixmap::from_vec(out, IntSize::from_wh(src.width(), src.height())?)
}

impl PinWindow {
    pub(super) fn color_fx(&self) -> ColorFx {
        self.fx
    }

    pub(super) fn toggle_grayscale(&mut self) {
        self.fx.grayscale = !self.fx.grayscale;
        self.rebuild_from_fx();
    }

    pub(super) fn toggle_invert(&mut self) {
        self.fx.invert = !self.fx.invert;
        self.rebuild_from_fx();
    }

    pub(super) fn adjust_brightness(&mut self, delta: i32) {
        if self.fx.adjust_brightness(delta) {
            self.rebuild_from_fx();
        }
    }

    /// 按当前 `geo_raw + fx` 重建显示像素与边框（尺寸不变，无需移动窗口）。
    fn rebuild_from_fx(&mut self) {
        let Some(next_raw) = apply_color_fx(&self.geo_raw, &self.fx) else {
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
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_FINAL);
        }
        self.preview_dirty = false;
        self.pad = next_pad;
        self.raw = next_raw;
        self.original = next_orig;
        self.text = None;
        if self.is_collapsed() {
            self.rebuild_collapsed_thumbnail();
            return;
        }
        let (w, h) = self.virtual_size();
        if !self.apply_virtual_scale_frame(w, h, false) {
            return;
        }
        let _ = self.rebind();
    }

    /// `0` 键 / 右键「重置全部处理」：还原几何变换、色彩滤镜、不透明度 100%、
    /// 缩放 100%（若处于缩略图折叠态一并展开）、清除 OCR，并保持屏幕中心不动。
    pub(super) fn reset_all(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_FINAL);
        }
        self.preview_dirty = false;
        self.clear_ocr();
        self.roi_crop = None;
        self.geo_ops.clear();
        self.hide_annotations = false;
        let next_raw = if self.annotations.is_empty() {
            self.base_raw.clone()
        } else {
            let baked = super::tools::bake_clean_with_annotations(&self.clean_raw, &self.annotations);
            self.base_raw = baked.clone();
            baked
        };
        let Some((next_orig, next_pad)) = border::frame_for_pin(
            &next_raw,
            self.show_border,
            border::min_interactive_frame_px(),
            super::theme_palette(),
        ) else {
            return;
        };
        self.pad = next_pad;
        self.geo_raw = next_raw.clone();
        self.raw = next_raw;
        self.fx = ColorFx::default();
        self.alpha = 255;
        self.collapsed = None;
        self.zoom_request = None;
        self.original = next_orig;
        self.text = None;
        let Some((win_w, vh)) = self.resync_viewport_for_new_original(1.0) else {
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
    use crate::pin::transform::{flip_h, rotate_cw};

    fn premul_pixmap(pixels: &[[u8; 4]]) -> Pixmap {
        let mut data = Vec::with_capacity(pixels.len() * 4);
        for p in pixels {
            data.extend_from_slice(p);
        }
        Pixmap::from_vec(data, IntSize::from_wh(pixels.len() as u32, 1).unwrap()).unwrap()
    }

    fn px(pm: &Pixmap, i: usize) -> [u8; 4] {
        let o = i * 4;
        [pm.data()[o], pm.data()[o + 1], pm.data()[o + 2], pm.data()[o + 3]]
    }

    fn assert_premul_invariant(pm: &Pixmap) {
        for p in pm.data().as_chunks::<4>().0 {
            let a = p[3];
            assert!(p[0] <= a && p[1] <= a && p[2] <= a, "premul 越界: {p:?}");
        }
    }

    #[test]
    fn identity_fx_returns_exact_copy() {
        let src = premul_pixmap(&[[120, 60, 30, 200], [0, 0, 0, 0], [255, 255, 255, 255]]);
        let out = apply_color_fx(&src, &ColorFx::default()).unwrap();
        assert_eq!(out.data(), src.data());
    }

    #[test]
    fn grayscale_bt709_and_semitransparent_invariant() {
        let src = premul_pixmap(&[
            [255, 0, 0, 255],   // 纯红 -> 54
            [0, 255, 0, 255],   // 纯绿 -> 182
            [0, 0, 255, 255],   // 纯蓝 -> 18
            [100, 50, 20, 128], // 半透明 -> 58
            [0, 0, 0, 0],       // 全透明 -> 保持 0
        ]);
        let fx = ColorFx {
            grayscale: true,
            ..Default::default()
        };
        let out = apply_color_fx(&src, &fx).unwrap();
        assert_premul_invariant(&out);
        assert_eq!(px(&out, 0), [54, 54, 54, 255]);
        assert_eq!(px(&out, 1), [182, 182, 182, 255]);
        assert_eq!(px(&out, 2), [18, 18, 18, 255]);
        assert_eq!(px(&out, 3), [58, 58, 58, 128]);
        assert_eq!(px(&out, 4), [0, 0, 0, 0]);
    }

    #[test]
    fn invert_respects_premul_alpha_and_double_invert_restores() {
        let src = premul_pixmap(&[[255, 255, 255, 255], [0, 0, 0, 255], [100, 50, 20, 128], [0, 0, 0, 0]]);
        let fx = ColorFx {
            invert: true,
            ..Default::default()
        };
        let inv = apply_color_fx(&src, &fx).unwrap();
        assert_premul_invariant(&inv);
        assert_eq!(px(&inv, 0), [0, 0, 0, 255]);
        assert_eq!(px(&inv, 1), [255, 255, 255, 255]);
        assert_eq!(px(&inv, 2), [28, 78, 108, 128]);
        assert_eq!(px(&inv, 3), [0, 0, 0, 0]);

        let back = apply_color_fx(&inv, &fx).unwrap();
        assert_eq!(back.data(), src.data());
    }

    #[test]
    fn brightness_scales_by_alpha_clamps_and_non_destructive_roundtrip() {
        let src = premul_pixmap(&[[100, 240, 10, 255], [100, 50, 20, 128], [0, 0, 0, 0]]);
        let mut fx = ColorFx::default();
        assert!(fx.adjust_brightness(50));
        let up = apply_color_fx(&src, &fx).unwrap();
        assert_premul_invariant(&up);
        // a=255, +50% -> delta=128: [228, 255, 138, 255]
        assert_eq!(px(&up, 0), [228, 255, 138, 255]);
        // a=128, +50% -> delta=64: [128, 114, 84, 128]
        assert_eq!(px(&up, 1), [128, 114, 84, 128]);
        assert_eq!(px(&up, 2), [0, 0, 0, 0]);

        // 钳位至 [-80, 80]
        assert!(fx.adjust_brightness(100));
        assert_eq!(fx.brightness, BRIGHTNESS_MAX);
        assert!(!fx.adjust_brightness(BRIGHTNESS_STEP));
        assert!(fx.adjust_brightness(-200));
        assert_eq!(fx.brightness, BRIGHTNESS_MIN);
        assert!(!fx.adjust_brightness(-BRIGHTNESS_STEP));

        let dn = apply_color_fx(&src, &fx).unwrap();
        assert_premul_invariant(&dn);
        assert_eq!(px(&dn, 0), [0, 36, 0, 255]);
        assert_eq!(px(&dn, 1), [0, 0, 0, 128]);

        // 回到 0：无损复原源像素（尽管中间发生过钳位）
        assert!(fx.adjust_brightness(80));
        assert_eq!(fx.brightness, 0);
        let restored = apply_color_fx(&src, &fx).unwrap();
        assert_eq!(restored.data(), src.data());
    }

    #[test]
    fn combined_geo_and_color_pipeline_resets_cleanly_to_base() {
        let mut base = Pixmap::new(2, 2).unwrap();
        let raw_px = [[200, 40, 20, 255], [60, 100, 80, 128], [10, 20, 30, 64], [0, 0, 0, 0]];
        for (i, p) in raw_px.iter().enumerate() {
            base.data_mut()[i * 4..i * 4 + 4].copy_from_slice(p);
        }
        let geo = flip_h(&rotate_cw(&base).unwrap()).unwrap();
        let fx = ColorFx {
            grayscale: true,
            invert: true,
            brightness: 30,
        };
        let processed = apply_color_fx(&geo, &fx).unwrap();
        assert_premul_invariant(&processed);
        assert_ne!(processed.data(), base.data());

        // 重置流程等价：geo_raw <- base_raw, fx <- default
        let reset = apply_color_fx(&base, &ColorFx::default()).unwrap();
        assert_eq!(reset.data(), base.data());
    }
}
