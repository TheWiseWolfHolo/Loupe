// SPDX-License-Identifier: GPL-3.0-only
//! 字体列表面板绘制：每行用该字体自身渲染，当前字体高亮。

use std::sync::Arc;

use tiny_skia::Pixmap;

use crate::overlay::SelRect;
use crate::render::glass::{GlassStyle, LensStyle, render_glass_lens, render_glass_surface};
use crate::render::text::FontSpec;
use crate::theme::Palette;

use super::super::label::{LABEL_SIZE_BASE, centered_text, fit_name};
use super::FontPanel;

/// 绘制面板；`current` 为当前字体族（高亮该行）。
pub(in crate::overlay) fn render(pixmap: &mut Pixmap, panel: &FontPanel, current: &str, p: &Palette) {
    let ui = panel.ui();
    let dark = p.bg[0] < 128;
    render_glass_surface(pixmap, panel.rect, ui.f(13.0), dark, ui.scale(), GlassStyle::Popover);
    for row in 0..panel.rows() {
        let Some((index, name, r)) = panel.row(row) else {
            break;
        };
        let selected = name == current;
        if selected {
            render_glass_lens(pixmap, r, ui.f(8.0), dark, ui.scale(), LensStyle::Active);
        } else if panel.hover == Some(index) {
            render_glass_lens(pixmap, r, ui.f(8.0), dark, ui.scale(), LensStyle::Hover);
        }
        // 每行用自己的字体渲染：所见即所选
        let family = Arc::from(name);
        let spec = FontSpec::from_parts(&family, ui.f(LABEL_SIZE_BASE + 1.0), false, false);
        let inset = ui.px(6.0);
        let text = fit_name(name, (r.w - ui.px(12.0)) as f32, &spec);
        let inner = SelRect {
            x: r.x + inset,
            w: (r.w - ui.px(12.0)).max(1),
            ..r
        };
        let color = if selected { p.accent_text } else { p.text };
        centered_text(pixmap, inner, &text, &spec, color);
    }
}
