// SPDX-License-Identifier: GPL-3.0-only
//! 遮挡、纹理马赛克与智能擦除子模式（扩展）：
//! 像素马赛克 / 菱形马赛克 / 六边形马赛克 / 毛玻璃 / 高斯模糊 / 纯色遮盖（含自动底色抹平）/ 智能擦除。

/// 纯色遮盖的「自动取周边底色（一键抹平）」哨兵色值（`alpha == 0` 区别于常规不透明色板）。
pub const AUTO_BG_COLOR: [u8; 4] = [0, 0, 0, 0];

/// 模糊与打码工具的七种渲染子模式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlurMode {
    /// 经典方形像素马赛克（默认）。
    #[default]
    Mosaic,
    /// 45° 菱形晶格马赛克。
    Diamond,
    /// 蜂窝六边形马赛克。
    Hexagon,
    /// 磨砂毛玻璃（模糊 + 晶粒折射偏移）。
    Frosted,
    /// 高斯模糊（多遍盒式平滑）。
    Gaussian,
    /// 纯色遮盖（支持选色或 `AUTO_BG_COLOR` 自动采样周边底色抹平）。
    Solid,
    /// 本地智能擦除（双层金字塔 Telea FMM 纹理修补）。
    Inpaint,
}

impl BlurMode {
    /// 工具栏第二行顺序。
    pub const ALL: [BlurMode; 7] = [
        BlurMode::Mosaic,
        BlurMode::Diamond,
        BlurMode::Hexagon,
        BlurMode::Frosted,
        BlurMode::Gaussian,
        BlurMode::Solid,
        BlurMode::Inpaint,
    ];

    /// 快捷键 `M` 顺序切换下一模式。
    pub fn next(self) -> Self {
        match self {
            BlurMode::Mosaic => BlurMode::Diamond,
            BlurMode::Diamond => BlurMode::Hexagon,
            BlurMode::Hexagon => BlurMode::Frosted,
            BlurMode::Frosted => BlurMode::Gaussian,
            BlurMode::Gaussian => BlurMode::Solid,
            BlurMode::Solid => BlurMode::Inpaint,
            BlurMode::Inpaint => BlurMode::Mosaic,
        }
    }

    /// 悬浮提示与菜单文案。
    pub fn label(self) -> &'static str {
        match self {
            BlurMode::Mosaic => "像素马赛克",
            BlurMode::Diamond => "菱形马赛克",
            BlurMode::Hexagon => "六边形马赛克",
            BlurMode::Frosted => "毛玻璃",
            BlurMode::Gaussian => "高斯模糊",
            BlurMode::Solid => "纯色遮盖",
            BlurMode::Inpaint => "智能擦除",
        }
    }

    /// 该模式是否受强度滑条影响（纯色与智能擦除不依赖强度值）。
    pub fn uses_strength(self) -> bool {
        !matches!(self, BlurMode::Solid | BlurMode::Inpaint)
    }
}

/// 判断颜色是否为「自动取周边底色」哨兵。
#[inline]
pub const fn is_auto_bg_color(c: [u8; 4]) -> bool {
    c[3] == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blur_mode_cycles_all_seven_modes() {
        let mut m = BlurMode::Mosaic;
        let seq = [
            BlurMode::Diamond,
            BlurMode::Hexagon,
            BlurMode::Frosted,
            BlurMode::Gaussian,
            BlurMode::Solid,
            BlurMode::Inpaint,
            BlurMode::Mosaic,
        ];
        for expected in seq {
            m = m.next();
            assert_eq!(m, expected);
        }
        assert!(is_auto_bg_color(AUTO_BG_COLOR));
        assert!(!is_auto_bg_color([20, 20, 19, 255]));
    }
}
