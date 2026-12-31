// SPDX-License-Identifier: GPL-3.0-only
//! 贴图柔和悬浮阴影与 1px 细边框（烘焙进分层窗口像素）：
//! 四周扩展 `BORDER_PAD = 8` 像素，提供 +2px 向下偏移的柔和阴影 + 紧贴内容边缘的
//! 1px 暖陶土细边框（约 70% 不透明度），白底截白图也能利落区分边界且不显生硬。

use std::sync::OnceLock;

use tiny_skia::{Pixmap, PixmapPaint, Transform};
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, KillTimer, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowPos};

use crate::overlay::geometry::SelRect;
use crate::overlay::shape::rounded_rect;
use crate::theme::Palette;

use super::window::PinWindow;
use super::zoom::TIMER_FINAL;

/// 四周扩展像素（7px 柔和阴影留白 + 1px 细边框；内容区在画布 `(8, 8)` 起）。
pub const BORDER_PAD: u32 = 8;

/// 贴图窗口最小可交互逻辑边长（像素），保证小图标/精灵图始终可拖拽、双击与右键关闭。
pub(super) const MIN_INTERACTIVE_SIDE: u32 = 36;

/// 细边框不透明度（约 70%，在浅/深壁纸上均清晰而不刺眼）。
const BORDER_ALPHA: u8 = 150;

/// 阴影向下偏移量（像素），营造贴图轻浮于桌面的层次感。
const SHADOW_Y_SHIFT: i32 = 2;
/// 阴影近边最大不透明度（/255）。
const SHADOW_MAX_ALPHA: f32 = 52.0;
/// 阴影衰减半径（像素，外缘恰好衰减到 0，避免窗口边界硬切边）。
const SHADOW_RADIUS: f32 = 6.2;
const LUT_DIM: usize = 7;

const fn premul_border(rgba: [u8; 4], alpha: u8) -> [u8; 4] {
    let a = alpha as u16;
    [
        (rgba[0] as u16 * a / 255) as u8,
        (rgba[1] as u16 * a / 255) as u8,
        (rgba[2] as u16 * a / 255) as u8,
        alpha,
    ]
}

/// 贴图 1px 细边框预乘 RGBA 颜色：纯净中性钛灰，在浅色和深色内容上都利落清晰、不抢画面。
pub(super) const BORDER_COLOR: [u8; 4] = premul_border([128, 128, 132, 255], BORDER_ALPHA);

/// 预计算 `(dx, dy) -> shadow_alpha` 高斯平滑衰减查找表，消除外圈微弱阶梯。
fn shadow_lut() -> &'static [[u8; LUT_DIM]; LUT_DIM] {
    static LUT: OnceLock<[[u8; LUT_DIM]; LUT_DIM]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut table = [[0u8; LUT_DIM]; LUT_DIM];
        for (dy, row) in table.iter_mut().enumerate() {
            for (dx, cell) in row.iter_mut().enumerate() {
                let dist = ((dx * dx + dy * dy) as f32).sqrt();
                let u = (dist / SHADOW_RADIUS).clamp(0.0, 1.0);
                let g = if u >= 1.0 {
                    0.0
                } else {
                    (-2.2 * u * u).exp() * (1.0 - u)
                };
                *cell = (SHADOW_MAX_ALPHA * g).round() as u8;
            }
        }
        table
    })
}

/// 计算画布像素 `(x, y)` 到偏移后阴影盒的距离并查表得到阴影 alpha。
#[inline]
fn shadow_alpha_at(x: i32, y: i32, sx0: i32, sx1: i32, sy0: i32, sy1: i32, lut: &[[u8; LUT_DIM]; LUT_DIM]) -> u8 {
    let dx = (sx0 - x).max(x - sx1).max(0) as usize;
    let dy = (sy0 - y).max(y - sy1).max(0) as usize;
    if dx >= LUT_DIM || dy >= LUT_DIM { 0 } else { lut[dy][dx] }
}

/// 给 premultiplied 内容图生成带柔和悬浮阴影与 1px 细边框的扩展像素图；
/// `on == false` 时原样返回（边框与阴影关闭）。
/// 返回图尺寸 = `(w + BORDER_PAD * 2, h + BORDER_PAD * 2)`，内容位于 `(BORDER_PAD, BORDER_PAD)`。
pub(super) fn with_border(src: &Pixmap, on: bool) -> Option<Pixmap> {
    if !on {
        return Some(src.clone());
    }
    let (w, h) = (src.width(), src.height());
    let pad = BORDER_PAD;
    let (ow, oh) = (w + pad * 2, h + pad * 2);
    let mut out = Pixmap::new(ow, oh)?;
    out.fill(tiny_skia::Color::TRANSPARENT);
    let data = out.data_mut();
    let ow_u = ow as usize;
    let pad_u = pad as usize;
    let w_u = w as usize;
    let h_u = h as usize;

    // 1) 柔和悬浮阴影（只扫四周 BORDER_PAD 外框带，不触碰内部内容像素）
    let lut = shadow_lut();
    let sx0 = pad as i32;
    let sx1 = (pad + w) as i32 - 1;
    let sy0 = pad as i32 + SHADOW_Y_SHIFT;
    let sy1 = (pad + h) as i32 - 1 + SHADOW_Y_SHIFT;
    let mut write_shadow_span = |y: usize, x0: usize, x1: usize| {
        let yi = y as i32;
        let row = y * ow_u;
        for x in x0..x1 {
            let a = shadow_alpha_at(x as i32, yi, sx0, sx1, sy0, sy1, lut);
            if a != 0 {
                data[(row + x) * 4 + 3] = a; // 预乘纯黑 [0, 0, 0, a]
            }
        }
    };
    if crate::settings::tuning::get().pin.shadow {
        for y in 0..pad_u {
            write_shadow_span(y, 0, ow_u);
        }
        for y in (pad_u + h_u)..(oh as usize) {
            write_shadow_span(y, 0, ow_u);
        }
        for y in pad_u..(pad_u + h_u) {
            write_shadow_span(y, 0, pad_u);
            write_shadow_span(y, pad_u + w_u, ow_u);
        }
    }

    // 2) 紧贴内容四周的 1px 柔和细边框（覆盖在阴影之上，四边色值统一利落）
    let bx0 = pad_u - 1;
    let bx1 = pad_u + w_u;
    let by0 = pad_u - 1;
    let by1 = pad_u + h_u;
    for y in [by0, by1] {
        let row = y * ow_u;
        for x in bx0..=bx1 {
            let o = (row + x) * 4;
            data[o..o + 4].copy_from_slice(&BORDER_COLOR);
        }
    }
    for y in (by0 + 1)..by1 {
        let row = y * ow_u;
        for x in [bx0, bx1] {
            let o = (row + x) * 4;
            data[o..o + 4].copy_from_slice(&BORDER_COLOR);
        }
    }

    // 3) 内容盖回（src 已 premultiplied，整行直接拷贝）
    let src_data = src.data();
    let row_bytes = w_u * 4;
    for y in 0..h_u {
        let src_row = &src_data[y * row_bytes..(y + 1) * row_bytes];
        let dst_off = ((pad_u + y) * ow_u + pad_u) * 4;
        data[dst_off..dst_off + row_bytes].copy_from_slice(src_row);
    }
    Some(out)
}

/// 按系统 DPI 计算当前最小可交互物理像素边长（至少 36px）。
pub(super) fn min_interactive_frame_px() -> u32 {
    let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() };
    let k = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
    (MIN_INTERACTIVE_SIDE as f32 * k)
        .round()
        .max(MIN_INTERACTIVE_SIDE as f32) as u32
}

/// 检测 straight / premultiplied 像素图的外缘 1px 轮廓是否含透明裁切（如套索、多边形、多窗口或透明 PNG 贴纸）。
/// 矩形截图、美化卡片、文本/色卡/文件卡片四周均为不透明（`alpha == 255`），返回 `false`。
pub(super) fn has_transparent_cutout(pm: &Pixmap) -> bool {
    let (w, h) = (pm.width() as usize, pm.height() as usize);
    if w == 0 || h == 0 {
        return false;
    }
    let data = pm.data();
    let alpha_at = |x: usize, y: usize| data[(y * w + x) * 4 + 3];
    let mut has_transparent_edge = false;
    for x in 0..w {
        if alpha_at(x, 0) < 250 || alpha_at(x, h - 1) < 250 {
            has_transparent_edge = true;
            break;
        }
    }
    if !has_transparent_edge {
        for y in 1..h.saturating_sub(1) {
            if alpha_at(0, y) < 250 || alpha_at(w - 1, y) < 250 {
                has_transparent_edge = true;
                break;
            }
        }
    }
    has_transparent_edge && data.as_chunks::<4>().0.iter().any(|px| px[3] != 0)
}

/// 决定新贴图的初始边框开关：不规则透明抠图默认无矩形外框与矩形投影，直接按实际形状浮在桌面；
/// 用户仍可随时按 `Y` 手动开关边框。
pub(super) fn default_border_for_pixmap(pm: &Pixmap, requested: bool) -> bool {
    requested && !has_transparent_cutout(pm)
}

/// 计算贴图四周安全扩展边距：正常尺寸沿用 `BORDER_PAD` 或 `0`；
/// 若宽或高小于 `min_side`，自动扩展对称留白使可点击卡片区双轴均达到 `>= min_side`。
pub(super) fn safe_pad_for_size(w: u32, h: u32, show_border: bool, min_side: u32) -> u32 {
    let base = if show_border { BORDER_PAD } else { 0 };
    if w >= min_side && h >= min_side {
        return base;
    }
    let shadow = if show_border { 4 } else { 0 };
    let target = min_side.saturating_add(shadow * 2);
    let need_w = target.saturating_sub(w).div_ceil(2);
    let need_h = target.saturating_sub(h).div_ceil(2);
    base.max(need_w).max(need_h)
}

/// 为贴图内容生成最终窗口帧与边距 `(framed, pad)`：
/// - 正常尺寸（宽和高均 `>= min_side`）直接走 `with_border`；
/// - 合法小图标（如 `3..35px`）居中包在 `>= min_side` 的暖色细边框卡片底上，
///   确保任意小图都清晰可见且 100% 可点击拖拽、双击或右键关闭，同时保持内容坐标对齐。
pub(super) fn frame_for_pin(
    src: &Pixmap,
    show_border: bool,
    min_side: u32,
    palette: &Palette,
) -> Option<(Pixmap, u32)> {
    let (w, h) = (src.width(), src.height());
    if w >= min_side && h >= min_side {
        let pad = if show_border { BORDER_PAD } else { 0 };
        return with_border(src, show_border).map(|pm| (pm, pad));
    }
    let pad = safe_pad_for_size(w, h, show_border, min_side);
    let (ow, oh) = (w + pad * 2, h + pad * 2);
    let mut out = Pixmap::new(ow, oh)?;
    let shadow = if show_border { 4i32 } else { 0 };
    let card_w = (ow as i32 - shadow * 2).max(1);
    let card_h = (oh as i32 - shadow * 2).max(1);
    let radius = 5.0f32;

    if show_border {
        for (expand, alpha) in [(3i32, 12u8), (2, 20u8), (1, 30u8)] {
            rounded_rect(
                &mut out,
                SelRect {
                    x: shadow - expand,
                    y: shadow - expand + 1,
                    w: card_w + expand * 2,
                    h: card_h + expand * 2,
                },
                radius + expand as f32,
                [0, 0, 0, alpha],
                None,
            );
        }
    }

    rounded_rect(
        &mut out,
        SelRect {
            x: shadow,
            y: shadow,
            w: card_w,
            h: card_h,
        },
        radius,
        [palette.bg[0], palette.bg[1], palette.bg[2], 246],
        Some(palette.border),
    );

    out.draw_pixmap(
        pad as i32,
        pad as i32,
        src.as_ref(),
        &PixmapPaint::default(),
        Transform::identity(),
        None,
    );
    Some((out, pad))
}

impl PinWindow {
    /// 切换边框：重新烘焙原图并重采样，保持内容左上角屏幕位置不动。
    pub(super) fn toggle_border(&mut self, on: bool) {
        if on == self.show_border {
            return;
        }
        let scale = self.scale();
        let rect = unsafe {
            let mut r = RECT::default();
            let _ = GetWindowRect(self.hwnd(), &mut r);
            r
        };
        let (cx, cy) = (
            rect.left + (self.pad as f32 * scale) as i32,
            rect.top + (self.pad as f32 * scale) as i32,
        );
        let Some((new_orig, new_pad)) =
            frame_for_pin(&self.raw, on, min_interactive_frame_px(), super::theme_palette())
        else {
            return;
        };
        self.show_border = on;
        self.pad = new_pad;
        self.original = new_orig;
        if self.is_collapsed() {
            return;
        }
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_FINAL);
        }
        self.preview_dirty = false;
        let (w, h) =
            super::zoom::clamped_size_for_pin(self.original.width(), self.original.height(), scale, self.is_tall_pin());
        if !self.apply_virtual_scale_frame(w, h, false) {
            return;
        }
        let (win_w, vh) = self.viewport_window_size();
        let noff = (new_pad as f32 * self.scale()).round() as i32;
        self.move_to.set(Some((cx - noff, cy - noff)));
        unsafe {
            let _ = SetWindowPos(
                self.hwnd(),
                Some(self.topmost_hwnd()),
                cx - noff,
                cy - noff,
                win_w as i32,
                vh as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        let _ = self.rebind();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::Color;

    fn px(pm: &Pixmap, x: u32, y: u32) -> [u8; 4] {
        let o = (y as usize * pm.width() as usize + x as usize) * 4;
        [pm.data()[o], pm.data()[o + 1], pm.data()[o + 2], pm.data()[o + 3]]
    }

    #[test]
    fn off_returns_same_size() {
        let mut p = Pixmap::new(4, 4).unwrap();
        p.fill(Color::from_rgba8(10, 20, 30, 255));
        let out = with_border(&p, false).unwrap();
        assert_eq!((out.width(), out.height()), (4, 4));
    }

    #[test]
    fn border_expands_adds_soft_shadow_and_frames_content() {
        let mut p = Pixmap::new(8, 8).unwrap();
        p.fill(Color::from_rgba8(200, 100, 50, 255));
        let out = with_border(&p, true).unwrap();
        let pad = BORDER_PAD;
        let (ow, oh) = (8 + pad * 2, 8 + pad * 2);
        assert_eq!((out.width(), out.height()), (ow, oh));

        // 紧贴内容的 1px 细边框四角与中点均为 BORDER_COLOR
        for (x, y) in [
            (pad - 1, pad - 1),
            (pad + 8, pad - 1),
            (pad - 1, pad + 8),
            (pad + 8, pad + 8),
            (pad - 1, pad + 4),
        ] {
            assert_eq!(px(&out, x, y), BORDER_COLOR, "细边框 ({x}, {y}) 颜色不符");
        }

        // 内容中心保持原色
        assert_eq!(px(&out, pad + 4, pad + 4), [200, 100, 50, 255]);

        // 下方阴影带明显深于上方且平滑衰减到最外缘 0（无切边）
        let below_near = px(&out, pad + 4, pad + 9)[3];
        let below_mid = px(&out, pad + 4, pad + 11)[3];
        let below_edge = px(&out, pad + 4, oh - 1)[3];
        let above_near = px(&out, pad + 4, pad - 2)[3];
        assert!(
            below_near > below_mid && below_mid > 0,
            "下方阴影应递减：{below_near} -> {below_mid}"
        );
        assert!(
            below_near > above_near,
            "下移阴影应深于上方：{below_near} vs {above_near}"
        );
        assert_eq!(below_edge, 0, "最外缘应衰减至 0，避免窗口切边");
        assert_eq!(px(&out, 0, 0)[3], 0, "极角应全透明");
    }

    #[test]
    fn transparent_content_still_framed_without_filling_interior() {
        let mut p = Pixmap::new(8, 8).unwrap();
        p.fill(Color::TRANSPARENT);
        let out = with_border(&p, true).unwrap();
        let pad = BORDER_PAD;
        assert_eq!(px(&out, pad - 1, pad - 1), BORDER_COLOR);
        assert_eq!(px(&out, pad + 4, pad + 4)[3], 0, "透明内容内部不应被阴影填充");
    }

    #[test]
    fn small_images_get_safe_clickable_frame_while_large_images_keep_exact_border() {
        use crate::theme::LIGHT;
        let mut small = Pixmap::new(8, 8).unwrap();
        small.fill(Color::from_rgba8(217, 119, 87, 255));

        let (framed_off, pad_off) = frame_for_pin(&small, false, MIN_INTERACTIVE_SIDE, &LIGHT).unwrap();
        assert!(framed_off.width() >= MIN_INTERACTIVE_SIDE && framed_off.height() >= MIN_INTERACTIVE_SIDE);
        assert_eq!(framed_off.width(), 8 + pad_off * 2);
        // 卡片底色不透明，整块 >= 36x36 均可点击
        assert!(px(&framed_off, 2, 2)[3] > 200, "小图安全框应可命中点击");
        // 内容居中且原色保持
        assert_eq!(px(&framed_off, pad_off + 4, pad_off + 4), [217, 119, 87, 255]);

        let (framed_on, pad_on) = frame_for_pin(&small, true, MIN_INTERACTIVE_SIDE, &LIGHT).unwrap();
        assert!(framed_on.width() >= MIN_INTERACTIVE_SIDE + 8);
        assert_eq!(framed_on.width(), 8 + pad_on * 2);
        assert_eq!(px(&framed_on, pad_on + 4, pad_on + 4), [217, 119, 87, 255]);

        // 正常大图仍严格走 with_border，无额外留白
        let mut big = Pixmap::new(100, 80).unwrap();
        big.fill(Color::from_rgba8(40, 80, 120, 255));
        let (big_off, big_pad) = frame_for_pin(&big, false, MIN_INTERACTIVE_SIDE, &LIGHT).unwrap();
        assert_eq!((big_off.width(), big_off.height(), big_pad), (100, 80, 0));
    }

    #[test]
    fn transparent_cutout_defaults_to_borderless_while_opaque_keeps_border() {
        let mut opaque = Pixmap::new(64, 64).unwrap();
        opaque.fill(Color::from_rgba8(245, 240, 232, 255));
        assert!(!has_transparent_cutout(&opaque));
        assert!(default_border_for_pixmap(&opaque, true));
        assert!(!default_border_for_pixmap(&opaque, false));

        // 模拟套索/多边形透明抠图：四周透明、中心不透明
        let mut cutout = Pixmap::new(64, 64).unwrap();
        cutout.fill(Color::TRANSPARENT);
        for y in 16..48usize {
            for x in 16..48usize {
                let o = (y * 64 + x) * 4;
                cutout.data_mut()[o..o + 4].copy_from_slice(&[217, 119, 87, 255]);
            }
        }
        assert!(has_transparent_cutout(&cutout));
        assert!(!default_border_for_pixmap(&cutout, true));
    }
}
