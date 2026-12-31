// SPDX-License-Identifier: GPL-3.0-only
//! 原生 Rust 无色缎面光学表面渲染引擎（纯 CPU 极速绘制，零背景采样模糊、零花屏串色、零显存常驻）：
//! - 严格无偏色 Achromatic Satin（深色黑曜石缎面 / 浅色瓷珠缎面，在纯黑/纯白/花哨截图上永远均一清晰）；
//! - 零 `powf` 四次超椭圆（P = 4）连续曲率圆角 + 内部快路径（跳过 80% 以上像素的 SDF 计算）；
//! - 顶部微光柔棱 + 1px 精密对比细边（无脏灰外影，仅 Popover 保留紧支集轻柔悬浮光晕）；
//! - 四档表面层级（`FloatingBar` / `Popover` / `Dock` / `InsetCard`）与克制单色高对比交互控件。

mod controls;

pub use controls::{render_glass_lens, render_glass_slider, render_glass_toggle};

use tiny_skia::{Pixmap, PremultipliedColorU8};

use crate::overlay::geometry::SelRect;

#[inline]
pub(super) fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// 光学表面层级（悬浮控件用纯净不透明缎面，设置分组用静面卡片）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlassStyle {
    /// 浮动工具栏 / 悬浮状态条 / 放大镜 / 提示胶囊：纯不透明缎面、零外影、1px 对比细边与微光顶棱。
    FloatingBar,
    /// 弹出菜单 / 面板 / 浮窗：略抬升的纯净不透明缎面 + 严格紧支集极轻悬浮光晕。
    Popover,
    /// 主窗内分段轨道 / 页签槽：低对比凹陷素面底槽、零外影。
    Dock,
    /// 设置内容区分组静面卡：轻盈静面底 + 顶边 1px 柔光棱，不抢控件焦点。
    InsetCard,
}

/// 内部交互控件样式（无色单色高对比美学，彻底零黑蓝、零悬停方框残影）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LensStyle {
    /// 选中态抬升胶囊（深色：亮石墨浮片配细白顶棱；浅色：纯白瓷片配发丝外边）。
    Active,
    /// 悬停态柔雾底色（纯柔和填充、零边框方框感）。
    Hover,
    /// 全条/全页唯一主操作高反差胶囊（深色：亮白瓷面配纯黑墨；浅色：黑曜石配纯白墨）。
    TintedAccent,
    /// 危险操作悬停态（克制哑光绯红）。
    TintedDanger,
    /// 数值胶囊 / 键帽 / 次级按钮。
    Keycap { hovered: bool, capturing: bool },
    /// 凹陷输入框 / 轨道槽底面。
    Field { focused: bool },
}

/// 连续曲率四次超椭圆（P = 4，纯乘法 + 硬件 `sqrt`，零 `powf`）有向距离 `d` 与单位外法线 `(nx, ny)`。
#[inline]
pub fn squircle_sdf_normal(px: f32, py: f32, hx: f32, hy: f32, radius: f32) -> (f32, f32, f32) {
    let r = radius.clamp(0.0, hx.min(hy));
    let ax = px.abs();
    let ay = py.abs();
    let qx = ax - (hx - r);
    let qy = ay - (hy - r);
    let sx = if px < 0.0 { -1.0 } else { 1.0 };
    let sy = if py < 0.0 { -1.0 } else { 1.0 };

    if r > 0.5 && qx > 0.0 && qy > 0.0 {
        let ux = (qx / r).max(1e-6);
        let uy = (qy / r).max(1e-6);
        let ux2 = ux * ux;
        let uy2 = uy * uy;
        let sum = ux2 * ux2 + uy2 * uy2;
        let norm = sum.sqrt().sqrt();
        let gx = ux2 * ux;
        let gy = uy2 * uy;
        let glen = (gx * gx + gy * gy).sqrt().max(1e-6);
        let norm3 = norm * norm * norm;
        let d = (norm - 1.0) * r * (norm3 / glen).min(1.0);
        (d, sx * gx / glen, sy * gy / glen)
    } else if qx > qy {
        (qx - r, sx, 0.0)
    } else {
        (qy - r, 0.0, sy)
    }
}

#[inline]
pub(super) fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn micro_grain(x: i32, y: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(374_761_393) ^ (y as u32).wrapping_mul(668_265_263);
    h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    h ^= h >> 16;
    (h & 0xFF) as f32 / 255.0 - 0.5
}

#[inline]
pub(super) fn premul_over(dst: PremultipliedColorU8, sr: f32, sg: f32, sb: f32, sa: f32) -> PremultipliedColorU8 {
    let sa = sa.clamp(0.0, 1.0);
    if sa <= 1e-4 {
        return dst;
    }
    if sa >= 0.999 {
        return opaque_premul(sr, sg, sb);
    }
    let inv = 1.0 - sa;
    let da = dst.alpha() as f32 / 255.0;
    let dr = dst.red() as f32 / 255.0;
    let dg = dst.green() as f32 / 255.0;
    let db = dst.blue() as f32 / 255.0;
    let oa = (sa + da * inv).clamp(0.0, 1.0);
    let or = (sr * sa + dr * inv).clamp(0.0, oa);
    let og = (sg * sa + dg * inv).clamp(0.0, oa);
    let ob = (sb * sa + db * inv).clamp(0.0, oa);
    PremultipliedColorU8::from_rgba(
        (or * 255.0 + 0.5) as u8,
        (og * 255.0 + 0.5) as u8,
        (ob * 255.0 + 0.5) as u8,
        (oa * 255.0 + 0.5) as u8,
    )
    .unwrap_or(dst)
}

#[inline]
fn opaque_premul(r: f32, g: f32, b: f32) -> PremultipliedColorU8 {
    PremultipliedColorU8::from_rgba(
        (r.clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
        (g.clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
        (b.clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
        255,
    )
    .unwrap_or(PremultipliedColorU8::TRANSPARENT)
}

/// 轻量静面分组卡片（专用于设置内容逻辑分组）。
fn render_inset_card(pixmap: &mut Pixmap, rect: SelRect, radius: f32, dark: bool, s: f32) {
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let x0 = (rect.x - 2).max(0);
    let y0 = (rect.y - 2).max(0);
    let x1 = (rect.x + rect.w + 2).min(pw);
    let y1 = (rect.y + rect.h + 2).min(ph);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let cx = rect.x as f32 + rect.w as f32 * 0.5;
    let cy = rect.y as f32 + rect.h as f32 * 0.5;
    let hx = rect.w as f32 * 0.5;
    let hy = rect.h as f32 * 0.5;
    let rim_w = (1.0 * s).clamp(0.9, 1.6);
    let inset = radius.max(rim_w * 1.5 + 1.0).ceil() as i32;
    let inner_x0 = rect.x + inset;
    let inner_x1 = rect.x + rect.w - inset;
    let inner_y0 = rect.y + inset;
    let inner_y1 = rect.y + rect.h - inset;
    let base_a = if dark { 0.044 } else { 0.86 };
    let pixels = pixmap.pixels_mut();

    for py in y0..y1 {
        let row_off = py as usize * pw as usize;
        let ly = py as f32 + 0.5 - cy;
        let y_inner = py >= inner_y0 && py < inner_y1;
        for px in x0..x1 {
            if y_inner && px >= inner_x0 && px < inner_x1 {
                let idx = row_off + px as usize;
                pixels[idx] = premul_over(pixels[idx], 1.0, 1.0, 1.0, base_a);
                continue;
            }
            let lx = px as f32 + 0.5 - cx;
            let (d, nx, ny) = squircle_sdf_normal(lx, ly, hx, hy, radius);
            let cov = smoothstep(0.65, -0.65, d);
            if cov <= 1e-4 {
                if !dark && d > -0.2 && d < 1.0 * s {
                    let line = (1.0 - d.max(0.0) / (1.0 * s)).clamp(0.0, 1.0);
                    let idx = row_off + px as usize;
                    pixels[idx] = premul_over(pixels[idx], 0.0, 0.0, 0.0, 0.065 * line);
                }
                continue;
            }
            let within = (-d).max(0.0);
            let mut a = base_a;
            if within < rim_w * 1.4 {
                let facing = (nx * -0.45 + ny * -0.89).max(0.0);
                let rt = smoothstep(rim_w * 1.4, 0.0, within);
                let rp = if dark {
                    (0.03 + 0.075 * facing) * rt
                } else {
                    (0.14 + 0.30 * facing) * rt
                };
                a = (a + rp).min(1.0);
            }
            let idx = row_off + px as usize;
            pixels[idx] = premul_over(pixels[idx], 1.0, 1.0, 1.0, a * cov);
        }
    }
}

/// 纯净无色缎面主表面绘制（纯不透明、零背景串色、零模糊性能消耗）。
pub fn render_glass_surface(
    pixmap: &mut Pixmap,
    rect: SelRect,
    radius: f32,
    dark: bool,
    scale: f32,
    style: GlassStyle,
) {
    render_glass_surface_with_cutout(pixmap, rect, radius, dark, scale, style, None);
}

/// 带不透明内部挖空的缎面主表面绘制（如放大镜中间 13×13 像素格，完全跳过内部着色）。
pub fn render_glass_surface_with_cutout(
    pixmap: &mut Pixmap,
    rect: SelRect,
    radius: f32,
    dark: bool,
    scale: f32,
    style: GlassStyle,
    cutout: Option<SelRect>,
) {
    if rect.w <= 1 || rect.h <= 1 {
        return;
    }
    let s = scale.max(0.5);
    if style == GlassStyle::InsetCard {
        render_inset_card(pixmap, rect, radius, dark, s);
        return;
    }

    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let shadow_pad = match style {
        GlassStyle::FloatingBar | GlassStyle::Dock => (2.0 * s).ceil() as i32,
        GlassStyle::Popover => (9.0 * s).ceil() as i32,
        GlassStyle::InsetCard => 2,
    };
    let draw_x0 = (rect.x - shadow_pad).max(0);
    let draw_y0 = (rect.y - shadow_pad).max(0);
    let draw_x1 = (rect.x + rect.w + shadow_pad).min(pw);
    let draw_y1 = (rect.y + rect.h + shadow_pad).min(ph);
    if draw_x1 <= draw_x0 || draw_y1 <= draw_y0 {
        return;
    }

    // 顶部到底部的极轻微缎面光感落差（严格无偏色 R = G = B，深浅底色均利落干净）
    let (top_v, bot_v, rim_base, rim_top, hairline_a) = match (style, dark) {
        // 深色黑曜石缎面（#1F1F21 -> #161618），亮细内棱 + 暗对比外缘在纯黑/纯白截图上都清晰分离
        (GlassStyle::FloatingBar, true) => (0.122f32, 0.088f32, 0.085f32, 0.12f32, 0.46f32),
        // 浅色瓷珠缎面（#F6F6F8 -> #EFEFF2），纯白选中瓷片在其上自然浮起、在纯白网页上也有利落边框
        (GlassStyle::FloatingBar, false) => (0.966, 0.938, 0.40, 0.55, 0.145),
        // 弹层略抬升半阶，层次更清澈
        (GlassStyle::Popover, true) => (0.140, 0.104, 0.095, 0.12, 0.50),
        (GlassStyle::Popover, false) => (0.976, 0.952, 0.35, 0.50, 0.145),
        // 设置分段底槽：平静凹陷素面
        (GlassStyle::Dock, true) => (0.072, 0.080, 0.055, 0.04, 0.30),
        (GlassStyle::Dock, false) => (0.910, 0.922, 0.0, 0.0, 0.085),
        (GlassStyle::InsetCard, _) => unreachable!(),
    };

    let cx = rect.x as f32 + rect.w as f32 * 0.5;
    let cy = rect.y as f32 + rect.h as f32 * 0.5;
    let hx = rect.w as f32 * 0.5;
    let hy = rect.h as f32 * 0.5;
    let rim_w = (1.05 * s).clamp(0.95, 1.8);
    let rim_band = rim_w * 1.35;
    let hairline_w = (1.0 * s).clamp(0.85, 1.6);
    let pop_feather = 7.5 * s;
    let inv_h = 1.0 / rect.h.max(1) as f32;

    let inner_margin = radius.max(rim_band + 1.0).ceil() as i32;
    let inner_x0 = rect.x + inner_margin;
    let inner_x1 = rect.x + rect.w - inner_margin;
    let inner_y0 = rect.y + inner_margin;
    let inner_y1 = rect.y + rect.h - inner_margin;
    let (cut_x0, cut_y0, cut_x1, cut_y1) = match cutout {
        Some(c) if c.w > 0 && c.h > 0 => (c.x, c.y, c.x + c.w, c.y + c.h),
        _ => (0, 0, 0, 0),
    };
    let has_cut = cut_x1 > cut_x0 && cut_y1 > cut_y0;

    let pixels = pixmap.pixels_mut();
    for py in draw_y0..draw_y1 {
        let row_off = py as usize * pw as usize;
        let ly = py as f32 + 0.5 - cy;
        let vf = ((py - rect.y) as f32 * inv_h).clamp(0.0, 1.0);
        let body_v = lerp(top_v, bot_v, vf);
        let body_px = opaque_premul(body_v, body_v, body_v);
        let y_inner = py >= inner_y0 && py < inner_y1;
        let y_cut = has_cut && py >= cut_y0 && py < cut_y1;

        for px in draw_x0..draw_x1 {
            if y_cut && px >= cut_x0 && px < cut_x1 {
                continue;
            }
            let idx = row_off + px as usize;
            if y_inner && px >= inner_x0 && px < inner_x1 {
                pixels[idx] = body_px;
                continue;
            }

            let lx = px as f32 + 0.5 - cx;
            let (d, nx, ny) = squircle_sdf_normal(lx, ly, hx, hy, radius);
            let cov = smoothstep(0.65, -0.65, d);

            if cov < 0.999 {
                let mut outer_a = 0.0f32;
                if style == GlassStyle::Popover && d > 0.0 && d < pop_feather {
                    let u = (d / pop_feather).clamp(0.0, 1.0);
                    let fall = (1.0 - u).powi(4);
                    outer_a += (if dark { 0.16 } else { 0.055 }) * fall;
                }
                if d > -0.2 && d < hairline_w {
                    let line = (1.0 - d.max(0.0) / hairline_w).clamp(0.0, 1.0);
                    let hl = hairline_a * line;
                    outer_a = (outer_a + hl * (1.0 - outer_a)).clamp(0.0, 0.56);
                }
                if outer_a > 1e-4 {
                    pixels[idx] = premul_over(pixels[idx], 0.0, 0.0, 0.0, outer_a * (1.0 - cov));
                }
            }
            if cov <= 1e-4 {
                continue;
            }

            let mut v = body_v;
            let within = (-d).max(0.0);
            if within < rim_band && (rim_base > 0.0 || rim_top > 0.0) {
                let rim_t = smoothstep(rim_band, 0.0, within);
                let top_facing = (nx * -0.25 + ny * -0.97).max(0.0);
                let rp = (rim_base + rim_top * top_facing) * rim_t;
                v = lerp(v, 1.0, rp);
            }
            pixels[idx] = if cov >= 0.999 {
                opaque_premul(v, v, v)
            } else {
                premul_over(pixels[idx], v, v, v, cov)
            };
        }
    }
}

/// 绘制设置面板「纯净无色建筑画布」（零泥斑光团、严格中性色、微粒防 8-bit 色带）。
pub fn render_studio_backdrop(pixmap: &mut Pixmap, dark: bool) {
    let w = pixmap.width() as usize;
    let h = pixmap.height() as usize;
    if w == 0 || h == 0 {
        return;
    }
    let hf = h.max(1) as f32;
    let pixels = pixmap.pixels_mut();
    let (top, bot) = if dark { (16.0f32, 11.0f32) } else { (249.0f32, 245.0f32) };
    for y in 0..h {
        let ny = y as f32 / hf;
        let base = lerp(top, bot, ny);
        let row = y * w;
        for x in 0..w {
            let g = micro_grain(x as i32, y as i32) * 0.9;
            let v = (base + g).clamp(0.0, 255.0) as u8;
            pixels[row + x] = PremultipliedColorU8::from_rgba(v, v, v, 255).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn squircle_sdf_is_negative_inside_zero_on_edge_and_positive_outside() {
        let (d_in, _, _) = squircle_sdf_normal(0.0, 0.0, 50.0, 20.0, 14.0);
        assert!(d_in < -15.0);
        let (d_edge, nx, ny) = squircle_sdf_normal(0.0, -20.0, 50.0, 20.0, 14.0);
        assert!(d_edge.abs() < 0.01);
        assert!(nx.abs() < 0.01 && ny < -0.99);
        let (d_out, _, _) = squircle_sdf_normal(60.0, 0.0, 50.0, 20.0, 14.0);
        assert!(d_out > 9.0);
    }

    #[test]
    fn refractive_glass_is_achromatic_and_catches_top_specular_rim() {
        for dark in [false, true] {
            let mut pm = Pixmap::new(160, 90).unwrap();
            for y in 0..90u32 {
                for x in 0..160u32 {
                    let stripe = if (x / 6) % 2 == 0 { 245 } else { 20 };
                    pm.pixels_mut()[(y * 160 + x) as usize] =
                        PremultipliedColorU8::from_rgba(stripe, stripe, stripe, 255).unwrap();
                }
            }
            let card = SelRect {
                x: 20,
                y: 20,
                w: 120,
                h: 50,
            };
            render_glass_surface(&mut pm, card, 16.0, dark, 1.0, GlassStyle::FloatingBar);
            let left_mid = pm.pixel(40, 45).unwrap();
            let right_mid = pm.pixel(120, 45).unwrap();
            let top_rim = pm.pixel(60, 20).unwrap();
            assert_eq!(
                left_mid, right_mid,
                "dark={dark} 纯缎面不应受底下黑白条纹影响出现一半一半"
            );
            assert!(
                (left_mid.blue() as i32 - left_mid.red() as i32).abs() <= 4,
                "dark={dark} 中心像素不应泛蓝：{left_mid:?}"
            );
            assert!(top_rim.red() >= left_mid.red(), "顶缘应有纯净细微高光棱线");
        }
    }

    #[test]
    fn cutout_skips_interior_pixels_untouched() {
        let mut pm = Pixmap::new(160, 160).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(12, 34, 56, 255));
        let card = SelRect {
            x: 10,
            y: 10,
            w: 140,
            h: 140,
        };
        let cutout = SelRect {
            x: 30,
            y: 30,
            w: 100,
            h: 100,
        };
        render_glass_surface_with_cutout(&mut pm, card, 14.0, true, 1.0, GlassStyle::FloatingBar, Some(cutout));
        let inside = pm.pixel(80, 80).unwrap();
        assert_eq!((inside.red(), inside.green(), inside.blue()), (12, 34, 56));
        let border = pm.pixel(20, 80).unwrap();
        assert_ne!((border.red(), border.green(), border.blue()), (12, 34, 56));
    }

    #[test]
    fn studio_backdrop_is_strictly_neutral_achromatic() {
        for dark in [false, true] {
            let mut pm = Pixmap::new(120, 80).unwrap();
            render_studio_backdrop(&mut pm, dark);
            let px = pm.pixel(20, 10).unwrap();
            assert_eq!(px.red(), px.green());
            assert_eq!(px.red(), px.blue());
        }
    }
}
