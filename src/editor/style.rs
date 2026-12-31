// SPDX-License-Identifier: GPL-3.0-only
//! 对象样式（颜色 / 线宽；：线型；：渐变）。
//! 从 `editor::mod` 拆出，控制单文件规模。

use super::{ArrowStyle, DEFAULT_GLOW_OPACITY, Gradient, LineStyle, clamp_glow_opacity};

/// 对象不透明度范围（Ctrl+滚轮可调，默认 1.0）。
pub const OPACITY_RANGE: (f32, f32) = (0.15, 1.0);

/// 对象样式。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    /// 描边/填充色（RGBA，alpha 支持矩形透明度）。
    /// 渐变时它是**代表色**（渐变中点，见 `with_gradient`）：文本、荧光笔、徽标反白数字等
    /// 只认单色的地方都用它。
    pub color: [u8; 4],
    /// 线性渐变：`Some` 时描边 / 填充 / 序号徽标走三色标渐变。
    pub gradient: Option<Gradient>,
    /// 线宽（物理像素）。
    pub width: f32,
    /// 线型：只对有描边的对象有意义。
    pub line: LineStyle,
    /// 箭头外观样式（仅 `Kind::Arrow` 使用）。
    pub arrow: ArrowStyle,
    /// 聚光灯背景暗化透明度百分比（15..=90，仅 `Kind::Glow` 使用）。
    pub glow_opacity: u8,
    /// 通用标注不透明度（0.15..=1.0，默认 1.0，Ctrl+滚轮连续调节）。
    pub opacity: f32,
}

impl Style {
    pub fn new(color: [u8; 4], width: f32) -> Self {
        Self {
            color,
            gradient: None,
            width,
            line: LineStyle::Solid,
            arrow: ArrowStyle::Solid,
            glow_opacity: DEFAULT_GLOW_OPACITY,
            opacity: 1.0,
        }
    }

    /// 调整对象不透明度（夹紧至 `OPACITY_RANGE`）。
    pub fn with_opacity(self, opacity: f32) -> Self {
        Self {
            opacity: opacity.clamp(OPACITY_RANGE.0, OPACITY_RANGE.1),
            ..self
        }
    }

    /// 融合 `opacity` 后的实际渲染 RGBA 色值。
    pub fn effective_color(&self) -> [u8; 4] {
        let a = ((self.color[3] as f32) * self.opacity.clamp(0.0, 1.0))
            .round()
            .clamp(0.0, 255.0) as u8;
        [self.color[0], self.color[1], self.color[2], a]
    }

    /// 换线型（构造当前样式时用，保留颜色与线宽）。
    pub fn with_line(self, line: LineStyle) -> Self {
        Self { line, ..self }
    }

    /// 换箭头样式（仅对箭头有效，保留其余样式字段）。
    pub fn with_arrow(self, arrow: ArrowStyle) -> Self {
        Self { arrow, ..self }
    }

    /// 换聚光灯背景暗化透明度百分比（15..=90）。
    pub fn with_glow_opacity(self, opacity: u8) -> Self {
        Self {
            glow_opacity: clamp_glow_opacity(opacity as i32),
            ..self
        }
    }

    /// 换成渐变涂色：代表色同步成渐变中点（文本 / 对比度 / 纯色回退用它）。
    /// alpha 跟对象原有透明度走（渐变不额外做透明度）。
    pub fn with_gradient(self, g: Gradient) -> Self {
        let g = g.with_alpha(self.color[3]);
        Self {
            color: g.representative(),
            gradient: Some(g),
            ..self
        }
    }

    /// 换回纯色（取消渐变）。
    pub fn with_solid(self, color: [u8; 4]) -> Self {
        Self {
            color,
            gradient: None,
            ..self
        }
    }

    /// 是否在用渐变涂色。
    pub fn is_gradient(&self) -> bool {
        self.gradient.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 渐变与 alpha：换成渐变后代表色变成中点色，alpha 跟原色走；换回纯色即清空渐变。
    #[test]
    fn gradient_and_solid_switch_keep_alpha() {
        let base = Style::new([255, 0, 0, 120], 3.0);
        assert!(!base.is_gradient());

        let g = Gradient::seed([255, 0, 0, 255]);
        let grad = base.with_gradient(g);
        assert!(grad.is_gradient());
        assert_eq!(grad.color[..3], g.representative()[..3], "代表色应为渐变中点");
        assert_eq!(grad.color[3], 120, "代表色 alpha 应跟原色");
        assert!(
            grad.gradient.unwrap().stops.iter().all(|s| s[3] == 120),
            "alpha 应跟原色"
        );

        let back = grad.with_solid([0, 0, 255, 120]);
        assert!(!back.is_gradient());
        assert_eq!(back.color, [0, 0, 255, 120]);
    }
}
