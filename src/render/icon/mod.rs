// SPDX-License-Identifier: GPL-3.0-only
//! 光学双层界面图标引擎：解析 `assets/icons/ui/` 的 24×24 精密矢量路径并按交互态动态分层绘制。
//! 支持 Apple SF Symbols Hierarchical / Duotone 双层光学层次：
//! - 先绘 `LayerRole::Tone` 半透明晶体玻璃内填层（静息轻透 ~11%，悬停 ~18%，激活充盈 ~30%）；
//! - 后绘 `LayerRole::Primary` 精密主轮廓（基准线宽 1.65，小尺寸防发虚自动保底），边缘如刀锋利落。

mod data;
mod svg;

pub use data::Icon;

use std::sync::OnceLock;

use tiny_skia::{Paint, Pixmap, Stroke, Transform};

/// 图标网格边长（SVG viewBox 单位）。
const GRID: f32 = 24.0;
/// 图标网格占按钮边长的比例：28px 按钮里为 17.5px，给液态玻璃透镜棱线留出呼吸空间。
const LIVE: f32 = 17.5 / 28.0;

/// 图标交互层级（驱动双色玻璃内填层的通透度跃迁）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IconState {
    /// 静息态：主轮廓清晰，Tone 层收敛为极轻透的玻璃底膜（0.55×）。
    Rest,
    /// 悬停态：Tone 层柔和提亮（0.90×），赋予轻微触感反馈。
    Hover,
    /// 选中/激活态：Tone 层充盈（1.50×），与抬升无色水晶透镜呼应形成体量跃迁。
    Active,
    /// 高反差纯单色态（如主 CTA 反转胶囊上的纯白/纯黑对勾，或禁用态）：关闭 Tone 层。
    Monochrome,
}

impl IconState {
    #[inline]
    fn tone_multiplier(self) -> f32 {
        match self {
            IconState::Rest => 0.55,
            IconState::Hover => 0.90,
            IconState::Active => 1.50,
            IconState::Monochrome => 0.0,
        }
    }
}

/// 已解析的图标几何，按 `Icon` 顺序缓存：首次绘制时解析一次。
fn glyphs() -> &'static [svg::SvgIcon] {
    static CACHE: OnceLock<Vec<svg::SvgIcon>> = OnceLock::new();
    CACHE.get_or_init(|| Icon::ALL.iter().map(|i| svg::parse(i.source())).collect())
}

/// 在边长 `size` 的按钮中心 `(cx, cy)` 绘制静息态图标（`size` 已含 DPI 缩放）。
pub fn draw(pixmap: &mut Pixmap, icon: Icon, cx: f32, cy: f32, size: f32, color: [u8; 4]) {
    draw_state(pixmap, icon, cx, cy, size, color, IconState::Rest);
}

/// 在边长 `size` 的按钮中心 `(cx, cy)` 按指定交互态绘制双层光学图标。
pub fn draw_state(pixmap: &mut Pixmap, icon: Icon, cx: f32, cy: f32, size: f32, color: [u8; 4], state: IconState) {
    draw_glyph_state(pixmap, icon, cx, cy, size * LIVE, color, state);
}

/// 按图标自身边长 `glyph` 绘制静息态图标（菜单、侧栏等场合）。
pub fn draw_glyph(pixmap: &mut Pixmap, icon: Icon, cx: f32, cy: f32, glyph: f32, color: [u8; 4]) {
    draw_glyph_state(pixmap, icon, cx, cy, glyph, color, IconState::Rest);
}

/// 按图标自身边长 `glyph` 与交互态绘制双层光学图标（先 Tone 后 Primary，小尺寸自动保底线宽）。
pub fn draw_glyph_state(
    pixmap: &mut Pixmap,
    icon: Icon,
    cx: f32,
    cy: f32,
    glyph: f32,
    color: [u8; 4],
    state: IconState,
) {
    let k = glyph / GRID;
    if k <= 0.0 {
        return;
    }
    let (ox, oy) = ((cx - glyph * 0.5).round(), (cy - glyph * 0.5).round());
    let transform = Transform::from_translate(ox, oy).pre_scale(k, k);
    let tone_mul = state.tone_multiplier();
    // 15px 以下小图标做极克制的最小屏宽保底，避免 100% DPI 下细笔划发虚断笔
    let min_stroke_u = if glyph <= 15.5 { 1.08 / k } else { 0.0 };
    let icon_data = &glyphs()[icon as usize];

    for pass_role in [svg::LayerRole::Tone, svg::LayerRole::Primary] {
        if pass_role == svg::LayerRole::Tone && tone_mul <= 0.0 {
            continue;
        }
        for node in &icon_data.paths {
            if node.role != pass_role {
                continue;
            }
            let op = match pass_role {
                svg::LayerRole::Tone => (node.base_opacity * tone_mul).clamp(0.0, 0.55),
                svg::LayerRole::Primary => node.base_opacity,
            };
            let alpha = ((color[3] as f32) * op).round().clamp(0.0, 255.0) as u8;
            if alpha == 0 {
                continue;
            }
            let mut paint = Paint::default();
            paint.set_color_rgba8(color[0], color[1], color[2], alpha);
            paint.anti_alias = true;
            match node.mode {
                svg::DrawMode::Fill(rule) => {
                    pixmap.fill_path(&node.path, &paint, rule, transform, None);
                }
                svg::DrawMode::Stroke { width, cap, join } => {
                    let stroke = Stroke {
                        width: width.max(min_stroke_u),
                        line_cap: cap,
                        line_join: join,
                        ..Default::default()
                    };
                    pixmap.stroke_path(&node.path, &paint, &stroke, transform, None);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 渲染到正方形画布，返回（透明加权有效墨量, 是否触碰画布边缘）。
    fn render(icon: Icon, side: u32, state: IconState) -> (f32, bool) {
        let mut pm = Pixmap::new(side, side).expect("画布创建失败");
        let c = side as f32 / 2.0;
        draw_state(&mut pm, icon, c, c, side as f32, [255, 255, 255, 255], state);
        let (mut ink_sum, mut touches) = (0.0f32, false);
        for y in 0..side {
            for x in 0..side {
                let a = pm.pixel(x, y).expect("像素越界").alpha();
                if a == 0 {
                    continue;
                }
                ink_sum += a as f32 / 255.0;
                if x == 0 || y == 0 || x == side - 1 || y == side - 1 {
                    touches = true;
                }
            }
        }
        (ink_sum / (side * side) as f32, touches)
    }

    #[test]
    fn every_icon_parses() {
        for &icon in Icon::ALL {
            assert!(!glyphs()[icon as usize].paths.is_empty(), "{icon:?} 没有解析出路径");
        }
    }

    #[test]
    fn icons_fit_inside_button() {
        for &icon in Icon::ALL {
            let (_, touches) = render(icon, 26, IconState::Active);
            assert!(!touches, "{icon:?} 顶到按钮边缘（光学留白被吃掉）");
        }
    }

    #[test]
    fn icon_weight_is_balanced() {
        for &icon in Icon::ALL {
            let (ink, _) = render(icon, 26, IconState::Rest);
            assert!(
                (0.012..=0.26).contains(&ink),
                "{icon:?} 静息有效墨量 {ink:.3} 超出 1.2%～26%"
            );
        }
    }

    #[test]
    fn icons_stay_centered_at_any_size() {
        for &icon in Icon::ALL {
            let (_, touches) = render(icon, 48, IconState::Rest);
            assert!(!touches, "{icon:?} 在 48px 下顶到边缘");
        }
    }
}

#[cfg(test)]
mod grid_tests {
    use super::*;

    /// 所有图标共用 24 单位网格，线宽收敛在光学区间 `1.2..=2.0`，Tone 层克制不黑坨。
    #[test]
    fn every_icon_uses_the_shared_grid_and_optical_stroke() {
        for &icon in Icon::ALL {
            assert!(
                icon.source().contains("viewBox=\"0 0 24 24\""),
                "{icon:?} 不在 24 网格上"
            );
            let g = &glyphs()[icon as usize];
            let [x0, y0, x1, y1] = g.bounds;
            assert!(
                x0 >= 0.0 && y0 >= 0.0 && x1 <= GRID && y1 <= GRID,
                "{icon:?} 越出网格：{:?}",
                g.bounds
            );
            for node in &g.paths {
                if let svg::DrawMode::Stroke { width, .. } = node.mode {
                    assert!(
                        (1.2..=2.0).contains(&width),
                        "{icon:?} 线宽 {width} 超出光学区间 [1.2, 2.0]"
                    );
                }
                if node.role == svg::LayerRole::Tone {
                    assert!(
                        (0.10..=0.45).contains(&node.base_opacity),
                        "{icon:?} Tone 透明度 {} 超出克制区间",
                        node.base_opacity
                    );
                }
            }
        }
    }
}
