// SPDX-License-Identifier: GPL-3.0-only
//! 悬浮状态条（录屏、长截图、步骤记录）共用的液态玻璃控件：底板胶囊、开关透镜与操作按钮。
//! 三条状态条各自排版，但同一种控件统一采用液态玻璃光感语言。

use tiny_skia::{Pixmap, Transform};

use super::geometry::SelRect;
use super::ui::Ui;
use crate::editor::Point;
use crate::render::glass::{LensStyle, render_glass_lens};
use crate::render::text::{self as dwrite, FontSpec};
use crate::theme::Palette;

/// 控件字号。
const FONT: f32 = 12.5;

/// 按钮的分量：一条状态条上最多一个 `Primary`。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// 主操作：光学湛蓝染色液态玻璃。
    Primary,
    /// 普通操作：雕塑半透明玻璃胶囊。
    Quiet,
    /// 放弃类操作：平时轻静玻璃，悬停转为红宝石透光玻璃。
    Danger,
}

/// 悬浮状态条通用液态玻璃胶囊底板（大圆角饱满胶囊 + 菲涅尔高光棱线 + 柔影）。
pub(crate) fn bar_surface(pixmap: &mut Pixmap, rect: SelRect, radius_base: f32, ui: Ui, p: &Palette) {
    let rad = (rect.h as f32 * 0.46).min(ui.f(radius_base.max(15.0)));
    crate::theme::chrome::draw_editorial_card(
        pixmap,
        rect,
        rad,
        p,
        ui.scale(),
        crate::theme::chrome::ShadowStyle::Compact,
    );
}

/// 开关片：开启时抬升为晶透活动液态玻璃透镜，关闭时安静透明、悬停轻亮反光。
pub(crate) fn toggle(pixmap: &mut Pixmap, r: SelRect, label: &str, on: bool, hovered: bool, ui: Ui, p: &Palette) {
    let dark = p.bg[0] < 128;
    let rad = (r.h as f32 * 0.46).min(ui.f(12.0));
    let ink = match (on, hovered) {
        (true, _) => {
            render_glass_lens(pixmap, r, rad, dark, ui.scale(), LensStyle::Active);
            p.accent_text
        }
        (false, true) => {
            render_glass_lens(pixmap, r, rad, dark, ui.scale(), LensStyle::Hover);
            p.text
        }
        (false, false) => p.text_dim,
    };
    label_in(pixmap, r, label, ui, ink);
}

/// 文字按钮：主操作采用染色液态玻璃，次操作采用雕塑透光玻璃胶囊。
pub(crate) fn button(pixmap: &mut Pixmap, r: SelRect, label: &str, kind: Kind, hovered: bool, ui: Ui, p: &Palette) {
    let dark = p.bg[0] < 128;
    let rad = (r.h as f32 * 0.46).min(ui.f(12.0));
    let (style, ink) = match (kind, hovered) {
        (Kind::Primary, _) => (LensStyle::TintedAccent, p.on_accent),
        (Kind::Danger, true) => (LensStyle::TintedDanger, p.on_accent),
        (_, _) => (
            LensStyle::Keycap {
                hovered,
                capturing: false,
            },
            p.text,
        ),
    };
    render_glass_lens(pixmap, r, rad, dark, ui.scale(), style);
    label_in(pixmap, r, label, ui, ink);
}

/// 在矩形内居中画控件文字。
pub(crate) fn label_in(pixmap: &mut Pixmap, r: SelRect, label: &str, ui: Ui, color: [u8; 4]) {
    let spec = FontSpec::ui_medium(ui.f(FONT));
    let (tw, th) = dwrite::measure(label, &spec);
    let x = r.x as f32 + (r.w as f32 - tw) / 2.0;
    let y = r.y as f32 + (r.h as f32 - th) / 2.0;
    dwrite::draw(pixmap, Point::new(x, y), label, &spec, color, Transform::identity());
}
