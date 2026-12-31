// SPDX-License-Identifier: GPL-3.0-only
//! 「变量说明」浮层：等宽变量名 + 无衬线释义双列排布。

use tiny_skia::Pixmap;

use crate::output::quick::VARS;
use crate::overlay::geometry::SelRect;
use crate::render::text::{self as dwrite, FontSpec};
use crate::theme::chrome::{ShadowStyle, draw_editorial_card};

use super::super::Panel;
use super::super::controls::{Item, RowId, W};
use super::super::draw::draw_spec_vcenter;

/// 「变量说明」浮层的矩形：贴在按钮下方，右对齐内容区右缘，塞不下翻到上方。
pub(super) fn help_rect(panel: &Panel) -> Option<SelRect> {
    let layout = panel.layout();
    let anchor = layout.items.iter().find_map(|it| match it {
        Item::Row(r) if r.id == RowId::VarHelp => Some(r.rect),
        _ => None,
    })?;
    let s = panel.scale;
    let mono = FontSpec::mono_medium(13.0 * s);
    let ui = FontSpec::ui(13.0 * s);
    let gap = 16.0 * s;
    let var_col = VARS
        .iter()
        .map(|(n, _)| dwrite::measure(n, &mono).0)
        .fold(0.0f32, f32::max);
    let desc_col = VARS
        .iter()
        .map(|(_, d)| dwrite::measure(d, &ui).0)
        .fold(0.0f32, f32::max);
    let line_h = (22.0 * s) as i32;
    let pad = (12.0 * s) as i32;
    let bw = ((var_col + gap + desc_col).ceil() as i32 + pad * 2).min((W as f32 * s) as i32 - 2 * pad);
    let bh = line_h * VARS.len() as i32 + pad * 2;
    let right = anchor.x + anchor.w;
    let bottom_limit = layout.height - pad;
    let y = if anchor.y + anchor.h + bh <= bottom_limit {
        anchor.y + anchor.h
    } else {
        (anchor.y - bh).max(pad)
    };
    Some(SelRect {
        x: (right - bw).max(pad),
        y,
        w: bw,
        h: bh,
    })
}

/// 画「变量说明」浮层。
pub(in crate::settings::panel) fn draw_help(pixmap: &mut Pixmap, panel: &Panel) {
    if !panel.var_help {
        return;
    }
    let Some(rect) = help_rect(panel) else {
        return;
    };
    let p = panel.palette;
    let s = panel.scale;
    draw_editorial_card(pixmap, rect, 10.0 * s, p, s, ShadowStyle::Compact);
    let mono = FontSpec::mono_medium(13.0 * s);
    let ui = FontSpec::ui(13.0 * s);
    let pad = (12.0 * s) as i32;
    let line_h = (22.0 * s) as i32;
    let var_col = VARS
        .iter()
        .map(|(n, _)| dwrite::measure(n, &mono).0)
        .fold(0.0f32, f32::max);
    let desc_x = rect.x as f32 + pad as f32 + var_col + 16.0 * s;
    for (i, (name, desc)) in VARS.iter().enumerate() {
        let y = rect.y + pad + i as i32 * line_h;
        draw_spec_vcenter(pixmap, (rect.x + pad) as f32, y, line_h, name, &mono, p.accent_text);
        draw_spec_vcenter(pixmap, desc_x, y, line_h, desc, &ui, p.text_dim);
    }
}
