// SPDX-License-Identifier: GPL-3.0-only
//! 无色光学水晶液态玻璃交互原语：抬升光学透镜、雕塑滑块与高反差单色开关。

use tiny_skia::Pixmap;

use crate::overlay::geometry::SelRect;

use super::{LensStyle, lerp, premul_over, smoothstep, squircle_sdf_normal};

/// 绘制液态玻璃内部抬升光学透镜（纯净无色单色反差美学，零黑蓝）。
pub fn render_glass_lens(pixmap: &mut Pixmap, rect: SelRect, radius: f32, dark: bool, scale: f32, style: LensStyle) {
    if rect.w <= 1 || rect.h <= 1 {
        return;
    }
    let s = scale.max(0.5);
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let pad = (2.0 * s).ceil() as i32;
    let x0 = (rect.x - pad).max(0);
    let y0 = (rect.y - pad).max(0);
    let x1 = (rect.x + rect.w + pad).min(pw);
    let y1 = (rect.y + rect.h + pad).min(ph);
    if x1 <= x0 || y1 <= y0 {
        return;
    }

    let cx = rect.x as f32 + rect.w as f32 * 0.5;
    let cy = rect.y as f32 + rect.h as f32 * 0.5;
    let hx = rect.w as f32 * 0.5;
    let hy = rect.h as f32 * 0.5;
    let rim_w = (1.15 * s).clamp(1.0, 2.0);
    let rim_band = rim_w * 1.35;
    let gloss_band = 4.5 * s;
    let hairline_w = (0.85 * s).clamp(0.7, 1.3);
    let needs_hairline = !dark
        && matches!(
            style,
            LensStyle::Active | LensStyle::Keycap { .. } | LensStyle::Field { .. }
        );
    let has_rim = !matches!(style, LensStyle::Hover);
    let inner_margin = if has_rim {
        radius.max(gloss_band + 1.0).ceil() as i32
    } else {
        radius.max(2.0).ceil() as i32
    };
    let inner_x0 = rect.x + inner_margin;
    let inner_x1 = rect.x + rect.w - inner_margin;
    let inner_y0 = rect.y + inner_margin;
    let inner_y1 = rect.y + rect.h - inner_margin;
    let inv_h = 1.0 / rect.h.max(1) as f32;
    let pixels = pixmap.pixels_mut();

    for py in y0..y1 {
        let row_off = py as usize * pw as usize;
        let ly = py as f32 + 0.5 - cy;
        let vf = ((py - rect.y) as f32 * inv_h).clamp(0.0, 1.0);
        let y_inner = py >= inner_y0 && py < inner_y1;
        let (base_r, base_g, base_b, base_a, rim_strength, dark_rim): (f32, f32, f32, f32, f32, bool) = match style {
            LensStyle::Active => {
                if dark {
                    let alpha = lerp(0.18, 0.13, vf);
                    (1.0, 1.0, 1.0, alpha, 0.24, false)
                } else {
                    (1.0, 1.0, 1.0, 1.0, 0.35, false)
                }
            }
            LensStyle::Hover => {
                // 悬停态只给极柔和的纯雾面底色，彻底零边框线，绝不产生生硬方框感
                if dark {
                    (1.0, 1.0, 1.0, 0.09, 0.0, false)
                } else {
                    (0.07, 0.07, 0.08, 0.06, 0.0, false)
                }
            }
            LensStyle::TintedAccent => {
                if dark {
                    let v = lerp(0.965, 0.905, vf);
                    (v, v, v, 1.0, 0.40, false)
                } else {
                    let v = lerp(0.145, 0.082, vf);
                    (v, v, v, 1.0, 0.22, false)
                }
            }
            LensStyle::TintedDanger => (
                lerp(0.83, 0.72, vf),
                lerp(0.29, 0.22, vf),
                lerp(0.32, 0.25, vf),
                0.96,
                0.20,
                false,
            ),
            LensStyle::Keycap { hovered, capturing } => {
                if capturing {
                    if dark {
                        (1.0, 1.0, 1.0, 0.20, 0.65, false)
                    } else {
                        (0.08, 0.08, 0.09, 0.10, 0.60, true)
                    }
                } else if dark {
                    let v = lerp(0.20, 0.16, vf) + if hovered { 0.045 } else { 0.0 };
                    (v, v, v, 0.96, if hovered { 0.24 } else { 0.14 }, false)
                } else {
                    let v = if hovered { 1.0 } else { lerp(0.935, 0.915, vf) };
                    (v, v, v, 0.98, if hovered { 0.35 } else { 0.14 }, false)
                }
            }
            LensStyle::Field { focused } => {
                if dark {
                    let v = if focused { 0.135 } else { 0.088 };
                    (v, v, v, 0.96, if focused { 0.52 } else { 0.14 }, false)
                } else if focused {
                    (1.0, 1.0, 1.0, 1.0, 0.52, true)
                } else {
                    // 浅色凹陷轨道与输入框：柔和冷银底槽，让纯白滑钮与选中瓷片一眼浮起
                    (0.875, 0.875, 0.892, 0.96, 0.16, true)
                }
            }
        };

        for px in x0..x1 {
            let idx = row_off + px as usize;
            if y_inner && px >= inner_x0 && px < inner_x1 {
                pixels[idx] = premul_over(pixels[idx], base_r, base_g, base_b, base_a);
                continue;
            }
            let lx = px as f32 + 0.5 - cx;
            let (d, nx, ny) = squircle_sdf_normal(lx, ly, hx, hy, radius);
            let cov = smoothstep(0.65, -0.65, d);

            // 内部控件零脏灰投影；仅浅色亮面瓷片外缘留 0.85px 精密发丝线，与浅底清晰分离
            if needs_hairline && cov < 0.999 && d > -0.2 && d < hairline_w {
                let line = (1.0 - d.max(0.0) / hairline_w).clamp(0.0, 1.0);
                let sa = 0.095 * line * (1.0 - cov);
                if sa > 1e-4 {
                    pixels[idx] = premul_over(pixels[idx], 0.0, 0.0, 0.0, sa);
                }
            }

            if cov <= 1e-4 {
                continue;
            }
            let (mut r, mut g, mut b, mut a) = (base_r, base_g, base_b, base_a);
            if has_rim {
                let within = (-d).max(0.0);
                if within < rim_band && rim_strength > 0.0 {
                    let facing = (nx * -0.35 + ny * -0.94).max(0.0);
                    let rt = smoothstep(rim_band, 0.0, within);
                    let target = if dark_rim { 0.08 } else { 1.0 };
                    let rp = (0.25 + 0.75 * facing) * rim_strength * rt;
                    r = lerp(r, target, rp);
                    g = lerp(g, target, rp);
                    b = lerp(b, target, rp);
                    a = a.max((rp * 0.85).min(1.0));
                }
            }

            pixels[idx] = premul_over(pixels[idx], r, g, b, a * cov);
        }
    }
}

/// 绘制无色高对比液态玻璃滑块（凹陷晶槽 + 单色填充条 + 雕塑椭圆水晶滑钮）。
#[allow(clippy::too_many_arguments)]
pub fn render_glass_slider(
    pixmap: &mut Pixmap,
    x0: f32,
    x1: f32,
    cy: f32,
    t: f32,
    active: bool,
    dark: bool,
    scale: f32,
) {
    let s = scale.max(0.5);
    let t = t.clamp(0.0, 1.0);
    let track_h = (5.0 * s).round().max(4.0) as i32;
    let track_r = track_h as f32 * 0.5;
    let full = SelRect {
        x: x0.round() as i32,
        y: (cy - track_r).round() as i32,
        w: (x1 - x0).round().max(track_h as f32) as i32,
        h: track_h,
    };
    render_glass_lens(pixmap, full, track_r, dark, s, LensStyle::Field { focused: false });

    let thumb_x = x0 + t * (x1 - x0);
    let filled_w = ((thumb_x - x0).round() as i32).max(track_h);
    if active && filled_w > 0 {
        let filled = SelRect {
            x: full.x,
            y: full.y,
            w: filled_w.min(full.w),
            h: track_h,
        };
        render_glass_lens(pixmap, filled, track_r, dark, s, LensStyle::TintedAccent);
    }

    let kw = (16.0 * s).round() as i32;
    let kh = (12.0 * s).round() as i32;
    let knob = SelRect {
        x: (thumb_x - kw as f32 * 0.5).round() as i32,
        y: (cy - kh as f32 * 0.5).round() as i32,
        w: kw,
        h: kh,
    };
    render_glass_lens(pixmap, knob, kh as f32 * 0.5, false, s, LensStyle::Active);
}

/// 绘制高反差单色光学开关（深色开：亮银晶透轨配纯白滑钮在右、关：暗槽配雾银滑钮在左；浅色开：墨黑轨配纯白滑钮）。
pub fn render_glass_toggle(pixmap: &mut Pixmap, track: SelRect, on: bool, dark: bool, scale: f32) {
    let s = scale.max(0.5);
    let r = track.h as f32 * 0.5;
    let track_style = match (on, dark) {
        (true, true) => LensStyle::Active,
        (true, false) => LensStyle::TintedAccent,
        (false, _) => LensStyle::Field { focused: false },
    };
    render_glass_lens(pixmap, track, r, dark, s, track_style);

    let pad = (2.0 * s).round().max(1.0) as i32;
    let kh = (track.h - pad * 2).max(6);
    let kw = ((kh as f32) * 1.24).round() as i32;
    let kx = if on {
        track.x + track.w - pad - kw
    } else {
        track.x + pad
    };
    let knob = SelRect {
        x: kx,
        y: track.y + pad,
        w: kw.min(track.w - pad * 2),
        h: kh,
    };
    if !on && dark {
        // 深色关闭态滑钮用柔和雾银，与右侧开启态纯白水晶滑钮一眼区分
        render_glass_lens(
            pixmap,
            knob,
            kh as f32 * 0.5,
            true,
            s,
            LensStyle::Keycap {
                hovered: true,
                capturing: false,
            },
        );
    } else {
        render_glass_lens(pixmap, knob, kh as f32 * 0.5, false, s, LensStyle::Active);
    }
}
