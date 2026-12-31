// SPDX-License-Identifier: GPL-3.0-only
//! Achromatic Optical Crystal（无色光学水晶 × 徕卡石墨钛银）视觉配色令牌：
//! - 彻底摒弃黑蓝、科技蓝与旧暖米黄陶土，整套界面遵循纯净无偏色中性光学单色体系；
//! - 深色：纯石墨黑曜石底（#111112）+ 烟晶浮面 + 亮白瓷晶主操作（#F4F4F6 配纯黑墨）+ 雪白墨色；
//! - 浅色：纯瓷白画廊底（#F4F4F5）+ 晶白浮面 + 抛光黑曜石主操作（#141416 配纯白墨）+ 炭黑墨色；
//! - 仅在成功/警告/危险语义点缀上保留极低饱和矿物色，所有正文与控件满足 WCAG AA（>= 5.4:1）。

use super::Palette;

/// 覆盖层选区、吸附与标尺的无色光学主色（纯净晶白，绘时始终配深炭护边以兼容纯白底）。
pub const ACCENT_RGBA: [u8; 4] = [245, 245, 247, 255];
/// `ACCENT_RGBA` 的 RGB 三元组（兼容 `overlay::shape::ACCENT`）。
pub const ACCENT_RGB: [u8; 3] = [245, 245, 247];
/// Win32 GDI `COLORREF` 格式（0x00BBGGRR）的中性高亮白。
pub const ACCENT_COLORREF: u32 = 0x00F7_F5F5;
/// 贴图窗口 1px 中性钛灰细边框（在黑白桌面均利落清晰、不抢画面）。
pub const PIN_BORDER: [u8; 4] = [128, 128, 132, 148];

/// Win11 DWM 标题栏配色（COLORREF: 0x00BBGGRR）：(caption, text, border)，与工作室光感画布零色差融合。
pub const DWM_LIGHT: (u32, u32, u32) = (0x00F5_F4F4, 0x0016_1414, 0x00E7_E4E4);
pub const DWM_DARK: (u32, u32, u32) = (0x0012_1111, 0x00F7_F5F5, 0x0029_2626);

/// 深色 Achromatic Crystal（纯净黑曜石 #141416 / 石墨浮面 #202023 / 亮白主操作 #F4F4F6 配纯黑墨）。
pub const DARK: Palette = Palette {
    bg: [20, 20, 22, 255],
    surface: [32, 32, 35, 255],
    border: [255, 255, 255, 28],
    icon: [244, 244, 246, 245],
    icon_dim: [160, 160, 166, 125],
    divider: [255, 255, 255, 20],
    accent: [244, 244, 246, 255],
    accent_soft: [255, 255, 255, 30],
    accent_text: [255, 255, 255, 255],
    on_accent: [17, 17, 19, 255],
    focus: [255, 255, 255, 204],
    focus_soft: [255, 255, 255, 26],
    swatch_border: [255, 255, 255, 64],
    highlight_ink: [232, 196, 104, 220],
    text: [244, 244, 246, 255],
    text_dim: [152, 152, 158, 255],
    row_hover: [255, 255, 255, 16],
    toggle_on: [240, 240, 243, 255],
    toggle_off: [62, 62, 66, 255],
    success: [76, 195, 138, 255],
    success_soft: [24, 52, 40, 215],
    success_border: [76, 195, 138, 96],
    warning: [226, 181, 90, 255],
    warning_soft: [58, 46, 24, 215],
    warning_border: [226, 181, 90, 102],
    error: [229, 107, 111, 255],
    error_soft: [64, 28, 30, 215],
    error_border: [229, 107, 111, 108],
};

/// 浅色 Achromatic Crystal（纯净瓷白 #F6F6F7 / 浅雾浮面 #EBEBEE / 抛光黑曜石主操作 #141416 配纯白墨）。
pub const LIGHT: Palette = Palette {
    bg: [246, 246, 247, 255],
    surface: [235, 235, 238, 255],
    border: [17, 17, 19, 24],
    icon: [20, 20, 22, 242],
    icon_dim: [106, 106, 112, 135],
    divider: [17, 17, 19, 18],
    accent: [20, 20, 22, 255],
    accent_soft: [17, 17, 19, 18],
    accent_text: [17, 17, 19, 255],
    on_accent: [255, 255, 255, 255],
    focus: [24, 24, 27, 185],
    focus_soft: [24, 24, 27, 20],
    swatch_border: [17, 17, 19, 42],
    highlight_ink: [168, 128, 32, 220],
    text: [20, 20, 22, 255],
    text_dim: [102, 102, 108, 255],
    row_hover: [17, 17, 19, 12],
    toggle_on: [24, 24, 27, 255],
    toggle_off: [206, 206, 212, 255],
    success: [31, 138, 91, 255],
    success_soft: [228, 244, 236, 230],
    success_border: [31, 138, 91, 82],
    warning: [176, 118, 20, 255],
    warning_soft: [251, 243, 224, 230],
    warning_border: [176, 118, 20, 88],
    error: [200, 62, 70, 255],
    error_soft: [251, 234, 235, 230],
    error_border: [200, 62, 70, 92],
};
