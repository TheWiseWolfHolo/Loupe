// SPDX-License-Identifier: GPL-3.0-only
//! 设置面板侧边栏分类图标与底部「光学检视镜」品牌尾标（完全内嵌于悬浮液态玻璃导航坞内）。

use tiny_skia::{FillRule, LineCap, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform};

use crate::editor::Point;
use crate::render::icon::{self, Icon, IconState};
use crate::render::text::{self as dwrite, FontSpec};

use super::controls::{NAV_W, Section};

/// 绘制侧边栏分类图标（支持选中态双色晶体提亮）。
pub(super) fn draw_section_icon(
    pixmap: &mut Pixmap,
    section: Section,
    x: f32,
    y: f32,
    size: f32,
    color: [u8; 4],
    active: bool,
) {
    let glyph = match section {
        Section::General => Icon::NavGeneral,
        Section::Toolbar => Icon::NavToolbar,
        Section::Hotkeys => Icon::NavHotkeys,
        Section::Save => Icon::NavSave,
        Section::Tuning => Icon::NavAppearance,
        Section::Translate => Icon::NavTranslate,
        Section::About => Icon::NavAbout,
    };
    let state = if active { IconState::Active } else { IconState::Rest };
    icon::draw_glyph_state(pixmap, glyph, x + size * 0.5, y + size * 0.5, size, color, state);
}

/// 绘制悬浮玻璃导航坞底部的极简光学品牌尾标（严格内缩于玻璃坞底缘，绝不贴边越界）。
pub(super) fn draw_sidebar_colophon(pixmap: &mut Pixmap, palette: &crate::theme::Palette, scale: f32, panel_h: i32) {
    let s = scale;
    let nav_w = NAV_W as f32 * s;
    let dock_pad_x = (10.0 * s).round();
    let dock_pad_y = (12.0 * s).round();
    let footer_h = 56.0 * s;
    let top_y = panel_h as f32 - dock_pad_y - footer_h;
    if top_y < 260.0 * s {
        return;
    }

    // 导航坞内极淡分隔细线（严格收在玻璃坞内左右各缩 12px）
    let inner_x = dock_pad_x + 12.0 * s;
    let inner_w = (nav_w - inner_x * 2.0).max(1.0);
    if let Some(rule) = Rect::from_xywh(inner_x, top_y, inner_w, 1.0) {
        let mut paint = Paint::default();
        paint.set_color_rgba8(
            palette.divider[0],
            palette.divider[1],
            palette.divider[2],
            palette.divider[3],
        );
        pixmap.fill_rect(rule, &paint, Transform::identity(), None);
    }

    // 无色光学水晶检视镜缩微矢量标（14×14）
    let mark_sz = 14.0 * s;
    let mark_x = inner_x;
    let mark_y = top_y + 12.0 * s;
    draw_loupe_mark(pixmap, mark_x, mark_y, mark_sz, palette.text);

    // 现代几何无衬线字标 Loupe（告别旧社论衬线混排）
    let word_spec = FontSpec::ui_medium(13.5 * s);
    let (_, wh) = dwrite::measure(crate::brand::APP_NAME, &word_spec);
    let wx = mark_x + mark_sz + 6.5 * s;
    let wy = mark_y + (mark_sz - wh) * 0.5;
    dwrite::draw(
        pixmap,
        Point::new(wx, wy),
        crate::brand::APP_NAME,
        &word_spec,
        palette.text,
        Transform::identity(),
    );

    // 等宽小版本号（位于底缘之上充足留白处）
    let ver = format!("v{}", env!("CARGO_PKG_VERSION"));
    let ver_spec = FontSpec::mono(10.5 * s);
    dwrite::draw(
        pixmap,
        Point::new(inner_x, top_y + 32.0 * s),
        &ver,
        &ver_spec,
        palette.text_dim,
        Transform::identity(),
    );
}

/// 绘制 Loupe 液态水晶取景器缩微矢量标（16×16 网格，呼应应用图标 B：透明晶圆内腔 + 四角取景括弧 + 中心十字准星）。
pub(super) fn draw_loupe_mark(pixmap: &mut Pixmap, x: f32, y: f32, size: f32, color: [u8; 4]) {
    let k = size / 16.0;
    let tr = Transform::from_scale(k, k).post_translate(x, y);

    // 1. 液态玻璃圆顶轻透内腔
    let mut tone_paint = Paint::default();
    tone_paint.set_color_rgba8(color[0], color[1], color[2], ((color[3] as f32) * 0.14) as u8);
    tone_paint.anti_alias = true;
    let mut lens = PathBuilder::new();
    lens.push_circle(8.0, 8.0, 6.8);
    if let Some(path) = lens.finish() {
        pixmap.fill_path(&path, &tone_paint, FillRule::Winding, tr, None);
    }

    // 2. 四角取景括弧
    let mut ink = Paint::default();
    ink.set_color_rgba8(color[0], color[1], color[2], color[3]);
    ink.anti_alias = true;
    let bracket_stroke = Stroke {
        width: 1.55,
        line_cap: LineCap::Round,
        line_join: tiny_skia::LineJoin::Round,
        ..Default::default()
    };
    let mut corners = PathBuilder::new();
    // 左上 / 右上 / 左下 / 右下
    corners.move_to(3.8, 6.2);
    corners.line_to(3.8, 3.8);
    corners.line_to(6.2, 3.8);
    corners.move_to(9.8, 3.8);
    corners.line_to(12.2, 3.8);
    corners.line_to(12.2, 6.2);
    corners.move_to(3.8, 9.8);
    corners.line_to(3.8, 12.2);
    corners.line_to(6.2, 12.2);
    corners.move_to(9.8, 12.2);
    corners.line_to(12.2, 12.2);
    corners.line_to(12.2, 9.8);
    if let Some(path) = corners.finish() {
        pixmap.stroke_path(&path, &ink, &bracket_stroke, tr, None);
    }

    // 3. 中心精微十字准星
    let mut cross = PathBuilder::new();
    cross.move_to(6.6, 8.0);
    cross.line_to(9.4, 8.0);
    cross.move_to(8.0, 6.6);
    cross.line_to(8.0, 9.4);
    if let Some(path) = cross.finish() {
        let cs = Stroke {
            width: 1.25,
            line_cap: LineCap::Round,
            ..Default::default()
        };
        pixmap.stroke_path(&path, &ink, &cs, tr, None);
    }
}
